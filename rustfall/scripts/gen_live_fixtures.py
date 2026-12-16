"""Write Live mode parity fixtures for Rustfall (crates/rustfall-live/).

tests/fixtures/live.json holds what the Python live code decides on its own,
without a model: target matching over accessibility elements (match_ax),
the choice question the resolver asks, the grounder's prompt, act outcomes
(act_failed), the energy check (voiced), resampling, usage costs, and the
live model's prompt and tools.

Run from the repo root after changing src/freefall/live/:

    PYTHONPATH=src python3 rustfall/scripts/gen_live_fixtures.py
"""

import array
import asyncio
import base64
import json
import sys
from pathlib import Path

from freefall.decide.base import Answer
from freefall.live import agent as agent_mod
from freefall.live.agent import act_failed, voiced
from freefall.live.base import Usage, resample_pcm16
from freefall.live.resolve import ProviderGrounder, Resolver, match_ax, words
from freefall.types import Frame

OUT = Path(__file__).resolve().parent.parent / "crates" / "rustfall-live" / "tests" / "fixtures" / "live.json"

FIXTURE = [
    dict(role="AXStaticText", value="Fixture", x=907, y=526, w=54, h=20),
    dict(role="AXTextField", placeholder="Search", id="search-field", x=907, y=558, w=259, h=20),
    dict(role="AXButton", label="Search", id="search-button", x=1172, y=558, w=57, h=20),
    dict(role="AXStaticText", id="result-label", value="Results for Jev", x=907, y=590, w=120, h=15),
    dict(role="AXButton", title="Jev result 1", id="result-1", x=907, y=612, w=90, h=16),
    dict(role="AXButton", title="Jev result 2", id="result-2", x=907, y=632, w=90, h=16),
    dict(role="AXButton", title="Jev result 3", id="result-3", x=907, y=652, w=90, h=16),
]

MAIL = [
    dict(role="AXButton", title="Send", x=10, y=10, w=40, h=20),
    dict(role="AXButton", title="Send Later", x=60, y=10, w=80, h=20),
    dict(role="AXTextField", placeholder="To", x=10, y=40, w=300, h=20),
    dict(role="AXTextField", placeholder="Subject", x=10, y=70, w=300, h=20),
    dict(role="AXTextArea", label="Message body", x=10, y=100, w=300, h=200),
    dict(role="AXCheckBox", title="Remember", x=10, y=310, w=20, h=20),
    dict(role="AXLink", title="Unsubscribe", x=10, y=340, w=80, h=12.5),
    dict(role="AXTab", title="Inbox", x=0, y=0, w=60, h=0),
    dict(role="AXRow", value="Meeting notes", x=400, y=100, w=300, h=20),
    dict(role="AXRow", value="Meeting agenda", x=400, y=120, w=300, h=20),
    dict(role="AXRow", value="Lunch", x=400, y=140, w=300, h=20),
    dict(role="AXGroup", label="Toolbar", x=0, y=0, w=800, h=40),
    dict(role="AXMenuItem", title="Copy", x=500, y=4, w=60, h=20),
    dict(role="AXMenuItem", title="Paste", x=560, y=4, w=60, h=20),
    dict(role="AXImage", label="Avatar", x=700, y=300, w=32, h=32),
    dict(role="AXCell", value=42, x=400, y=203.9, w=50, h=20),
    dict(role="AXCell", value=True, x=460, y=204.1, w=50, h=20),
]

TARGETS = [
    "search field",
    "the Search button",
    "second result",
    "the third result",
    "last result",
    "first result",
    "results",
    "Jev",
    "the fixture",
    "tenth result",
    "send",
    "send later button",
    "the subject field",
    "to field",
    "message body",
    "remember checkbox",
    "unsubscribe link",
    "inbox tab",
    "second meeting row",
    "the last meeting",
    "copy menu",
    "paste",
    "toolbar",
    "avatar image",
    "42",
    "true",
    "button",
    "field",
    "first field",
    "",
    "nothing here at all",
    "Sending",
    "class",
    "MEETINGS",
    "4th row",
    "second cell",
]

ACT = [
    'type "busy" (ok)',
    'type "error log" (ok, simulated)',
    'type "access denied" (ok)',
    "click 1036 568 (ok)",
    "click 1 2 (denied: risk 1.00 (not confirmed))",
    "click 1 2 (error: stale_target)",
    "press escape (skipped: interrupted)",
    "press escape (refused: guide mode never acts)",
    "busy: a delegated task is running (task stop to cancel it)",
    "denied: scripted",
    "no result",
    "",
    "   ",
    'point "go" (pointer error (offline), setup 1 ms)',
    'point "go" (pointer done, 1 steps, setup 1 ms)',
    'point "go" (pointer pressed, 2 steps)',
    'point "go" (pointer)',
    'press #3 (denied: risky element button "Send (ok)" (not confirmed))',
    'press #3 (denied: risky element link "Pay now (ok)" (not confirmed))',
    "press #3 (ok)",
    'click 5 5 (denied: risk 1.00 for button "A (ok" (not confirmed))',
    'press #3 (denied: risky element button "Send (ok) \\\\" (not confirmed))',
    'press #3 (denied: button "\\\\")',
    'press #3 (denied: button "Send (ok) \\" (not confirmed)',
    "something unexpected",
    "click 10 10 (skipped: the same action already ran in the last two turns)",
    "wait 300 (ok)",
    "ends with (ok)",
    "(ok) but not at the end",
    "press tab (okay then)",
    "x (busy)",
    "x (refused)",
]


def tone(seconds, amp, rate=24000, freq=220):
    """A triangle wave: plain arithmetic, so every OS writes the same bytes
    (libm's sin can differ by an ulp between macOS and Linux)."""
    n = int(seconds * rate)
    period = rate // freq
    peak = int(amp * 32767)
    a = array.array("h", (int(peak * (4 * abs((i % period) / period - 0.5) - 1)) for i in range(n)))
    return a.tobytes()


PCM = {
    "empty": b"",
    "one_byte": b"\x01",
    "silence": b"\0" * 9600,
    "quiet": tone(0.1, 0.005),
    "edge": tone(0.1, 0.0142),
    "loud": tone(0.1, 0.3),
    "late": b"\0" * 4800 + tone(0.1, 0.5),
    "odd": tone(0.01, 0.2) + b"\x7f",
    "short": tone(0.001, 0.9),
}


class Chooser:
    """Records the choice question and answers 'none of these'."""

    def __init__(self):
        self.questions = []

    async def decide(self, questions, images=None, state=None):
        self.questions.extend(questions)
        q = questions[0]
        return [Answer(name=q.name, kind=q.kind, choice="none of these")]


def choice_case(target, cands):
    chooser = Chooser()
    r = Resolver(None, None, lambda: None, chooser=chooser)
    asyncio.run(r._choose(target, cands))
    if not chooser.questions:
        return {"target": target, "question": None}
    q = chooser.questions[0]
    return {"target": target, "question": {"instructions": q.instructions, "options": q.options}}


class Space:
    def __init__(self, space):
        self.coordinate_space = space
        self.prompt = ""

    async def stream(self, msgs, images=None, max_tokens=0):
        self.prompt = msgs[-1].content
        yield ""


def grounder_prompt(space, target, w, h):
    g = ProviderGrounder.__new__(ProviderGrounder)
    g.provider, g.calls, g.input_tokens, g.output_tokens = Space(space), 0, 0, 0
    asyncio.run(g.locate(target, Frame(b"", w, h, 0.0)))
    return g.provider.prompt


def main():
    match = []
    for name, cands in (("fixture", FIXTURE), ("mail", MAIL)):
        for t in TARGETS:
            for threshold in (0.5, 0.3):
                m = match_ax(t, cands, threshold)
                index = None if m is None else next(i for i, c in enumerate(cands) if c is m[0])
                match.append({"set": name, "target": t, "threshold": threshold, "index": index, "score": m and m[1]})
    out = {
        "sets": {"fixture": FIXTURE, "mail": MAIL},
        "words": {t: words(t) for t in TARGETS + ["Héllo WORLD's results", "glass boxes", "the class's", "ÉCOLE"]},
        "match_ax": match,
        "choice": [
            choice_case("second result", FIXTURE),
            # Python's resolver needs string values here (a number would raise).
            choice_case("Bob's 'quoted' value", [c for c in MAIL if not isinstance(c.get("value"), (int, bool))]),
            choice_case("anything", [dict(role="AXButton", title="x", w=0, h=0)]),
            choice_case("long value", [dict(role="AXTextField", value="v" * 60 + "'", x=1, y=2, w=3, h=4)]),
        ],
        "grounder": [
            {"space": s, "target": t, "w": w, "h": h, "prompt": grounder_prompt(s, t, w, h)}
            for s, t, w, h in (("norm1000", "Search", 1000, 800), ("pixels", "the 'OK' button", 1280, 831))
        ],
        "act_failed": [{"status": s, "failed": act_failed(s)} for s in ACT],
        "voiced": [
            {"name": k, "pcm": base64.b64encode(v).decode(), "voiced": voiced(v), "voiced_005": voiced(v, 0.005)}
            for k, v in PCM.items()
        ],
        "resample": [
            {
                "pcm": base64.b64encode(pcm).decode(),
                "src": src,
                "dst": dst,
                "out": base64.b64encode(resample_pcm16(pcm, src, dst)).decode(),
            }
            for pcm, src, dst in (
                (tone(0.01, 0.3), 24000, 16000),
                (tone(0.01, 0.3), 16000, 24000),
                (tone(0.0075, 0.8, freq=1000), 24000, 16000),
                (tone(0.01, 0.3), 24000, 24000),
                (b"\x10\x00\xf0\xff\x00\x80", 48000, 16000),
            )
        ],
        "cost": [
            {"model": m, "usage": u, "cost": Usage(**u).cost(m), "total": Usage(**u).total()}
            for m, u in (
                ("gemini-4-live", dict(in_text=1000, in_audio=20000, in_image=5000, out_text=300, out_audio=8000)),
                ("gpt-realtime-2.1-mini", dict(in_text=1, in_audio=2, in_image=3, out_text=4, out_audio=5)),
                ("unknown", dict(in_text=10)),
            )
        ],
    }
    if sys.platform != "win32":
        out["prompt"] = agent_mod.LIVE_PROMPT
    out["tools"] = [{"name": t.name, "description": t.description, "parameters": t.parameters} for t in agent_mod.TOOLS]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(out, indent=1, ensure_ascii=False) + "\n")
    print(f"{len(match)} matches, {len(ACT)} outcomes -> {OUT.relative_to(Path.cwd())}")


if __name__ == "__main__":
    main()
