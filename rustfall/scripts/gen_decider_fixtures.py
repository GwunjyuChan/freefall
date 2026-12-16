"""Write the Python deciders' request bodies and answer parsing as fixtures
for Rustfall's parity test (crates/rustfall-brain/tests/decider_parity.rs).

Covers question validation, the structured decider's prompt and reply
parsing (fences, rows, types, ranges, probabilities, confidence), the
OpenAI Decisions body, and the System One (Jev, Nemotron) questions, bodies
and replies. Deterministic: CI regenerates it and fails when it changed.

    PYTHONPATH=src python3 rustfall/scripts/gen_decider_fixtures.py
"""

import asyncio
import json
import random
import time
from pathlib import Path

from freefall.decide import base as q
from freefall.decide.base import Question
from freefall.decide.jev import systemone_answers, systemone_questions
from freefall.decide.structured import _PROMPT, _rows, answers, validate
from freefall.types import Frame

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "rustfall" / "crates" / "rustfall-brain" / "tests" / "fixtures" / "deciders.json"
SEED = 20261218
JPEG = bytes(range(40))  # not a real picture: only its base64 travels


def qjson(x: Question) -> dict:
    return {"name": x.name, "kind": x.kind, "instructions": x.instructions, "options": x.options, "levels": x.levels}


def ajson(a) -> dict:
    return {
        "name": a.name,
        "kind": a.kind,
        "probability": a.probability,
        "choice": a.choice,
        "probabilities": list(a.probabilities.items()) if a.probabilities is not None else None,
        "score": a.score,
        "confidence": a.confidence,
        "backend": a.backend,
    }


QUESTION_SETS = [
    [q.risk(5)],
    [q.risk(3)],
    [q.step_done()],
    [q.addressed_to_agent(), q.needs_replan()],
    [q.target(["Send", "Cancel", "Save draft"])],
    [q.risk(5), q.step_done(), q.target(["a", "b"])],
    [Question("risk", "score", "x", levels=None)],
    [Question("x", "score", "x", levels=10), Question("y", "predicate", "y")],
]
INVALID_SETS = [
    [q.risk(5), q.risk(5)],
    [Question("", "predicate", "x")],
    [Question("t", "choice", "x", options=["a"])],
    [Question("t", "choice", "x", options=["a", "a"])],
    [Question("t", "choice", "x", options=None)],
    [Question("s", "score", "x", levels=1)],
    [Question("s", "score", "x", levels=11)],
    [Question("s", "score", "x", levels=0)],
]


def value(r: random.Random, kind: str, top: int):
    if r.random() < 0.7:
        return r.choice([0, 0.5, 1, 0.25] if kind == "predicate" else [0, 1, top, 1.5, 0.0])
    return r.choice(
        [
            0,
            1,
            0.5,
            top,
            top + 1,
            -0.1,
            1.5,
            True,
            "0.5",
            None,
            2,
            0.25,
            0.75,
        ]
    )


def row(r: random.Random, x: Question) -> dict:
    top = (x.levels or 5) - 1
    out: dict = {"name": x.name}
    if r.random() < 0.85:
        out["type"] = x.kind if r.random() < 0.9 else r.choice(["predicate", "score", "choice", 3])
    if x.kind == "predicate" and r.random() < 0.95:
        out["probability"] = value(r, x.kind, top)
    elif x.kind == "choice" and r.random() < 0.95:
        out["choice"] = r.choice(x.options + ["nope", 1])
        if r.random() < 0.6:
            ps = {o: r.choice([0.1, 0.8, 1, 0, 2]) for o in x.options}
            if r.random() < 0.15:
                ps.pop(x.options[0])
            if r.random() < 0.4:
                out["probabilities"] = [{"value": k, "probability": v} for k, v in ps.items()]
            else:
                out["probabilities"] = ps
    elif x.kind == "score" and r.random() < 0.95:
        out["score"] = value(r, x.kind, top)
    if r.random() < 0.2:
        out["confidence"] = r.choice([0.9, 1.2, "high", None])
    if r.random() < 0.05:
        out["probabilities"] = r.choice(["x", 3, [1, 2], [{"value": "a"}]])
    return out


def reply_rows(r: random.Random, qs: list[Question]) -> list:
    rows = [row(r, x) for x in qs]
    k = r.random()
    if k < 0.05:
        rows = rows[:-1]
    elif k < 0.1:
        rows = rows + rows[:1]
    elif k < 0.13:
        rows[0] = "not a row"
    elif k < 0.16:
        rows[0] = {k2: v for k2, v in rows[0].items() if k2 != "name"}
    r.shuffle(rows)
    return rows


def raw_reply(r: random.Random, rows) -> str:
    text = json.dumps({"answers": rows})
    k = r.random()
    if k < 0.15:
        return "```json\n" + text + "\n```"
    if k < 0.2:
        return "```" + text + "```"
    if k < 0.24:
        return "Sure: " + text
    if k < 0.27:
        return json.dumps(rows)
    if k < 0.3:
        return json.dumps({"answers": {"a": 1}})
    if k < 0.32:
        return "```"
    return "  " + text + "\n"


def outcome(fn):
    try:
        return {"ok": [ajson(a) for a in fn()]}
    except ValueError as e:
        return {"error": str(e)}


class Captured(Exception):
    pass


def capture(qs, text, state, images) -> dict:
    """The requests the Python deciders send, caught before the network."""
    import freefall.decide.jev as jev_mod
    import freefall.decide.nemotron as nem_mod
    import freefall.decide.openai_decisions as oa_mod
    from freefall.decide.structured import StructuredDecider

    out: dict = {}

    class Client:
        def __init__(self, *a, **k):
            pass

        async def __aenter__(self):
            return self

        async def __aexit__(self, *a):
            return False

        async def post(self, url, json=None, **k):
            out["_last"] = {"path": url.rsplit("/", 1)[1], "body": json}
            raise Captured

    oa_mod.client = lambda base: Client()
    nem_mod.client = lambda base: Client()
    jev_mod.httpx = type("httpx", (), {"AsyncClient": Client})

    class Provider:
        name = "x:y"

        def stream(self, messages, images=(), max_tokens=0):
            out["structured"] = {
                "messages": [[m.role, m.content] for m in messages],
                "images": len(images),
                "max_tokens": max_tokens,
            }
            raise Captured

    deciders = {
        "decisions": oa_mod.OpenAIDecisions(api_key="k"),
        "nemotron": nem_mod.NemotronDecider(),
        "jev_openrouter": jev_mod.JevDecider("typesafe/jev-1.14", api_key="k", openrouter=True),
        "jev": jev_mod.JevDecider("jev-latest", api_key="k"),
        "structured": StructuredDecider(Provider()),
    }
    for name, d in deciders.items():
        if name == "jev" and images:
            continue  # its asset ids are random
        try:
            asyncio.run(d.decide(qs, text=text, images=images, state=state))
        except Captured:
            pass
        except ValueError as e:
            out[name] = {"error": str(e)}
        if "_last" in out:
            out[name] = out.pop("_last")
    return out


def main() -> None:
    r = random.Random(SEED)
    start = time.perf_counter()
    validation = []
    for qs in QUESTION_SETS + INVALID_SETS:
        try:
            validate(qs)
            err = None
        except ValueError as e:
            err = str(e)
        validation.append({"questions": [qjson(x) for x in qs], "error": err})

    structured = []
    for _ in range(500):
        qs = r.choice(QUESTION_SETS)
        raw = raw_reply(r, reply_rows(r, qs))

        def parse(raw=raw, qs=qs):
            text = raw.strip()
            if text.startswith("```") and text.endswith("```"):
                text = text[3:-3].removeprefix("json").strip()
            return answers(qs, _rows(text), "structured:x", start)

        structured.append({"questions": [qjson(x) for x in qs], "raw": raw, "out": outcome(parse)})

    systemone = []
    for _ in range(300):
        qs = r.choice(QUESTION_SETS)
        table = {}
        for rw in reply_rows(r, qs):
            if not isinstance(rw, dict) or "name" not in rw:
                table[f"bad{len(table)}"] = rw
                continue
            name = rw.pop("name")
            if rw.get("type") == "predicate" and r.random() < 0.7:
                rw = {"type": "noul", **({"noul": rw["probability"]} if "probability" in rw else {})}
            table[name] = rw
        reply = r.choice([{"answers": table}, {"answers": table}, {"answers": table}, {"answers": []}, [], "x"])
        systemone.append(
            {
                "questions": [qjson(x) for x in qs],
                "reply": reply,
                "out": outcome(lambda qs=qs, reply=reply: systemone_answers(qs, reply, "typesafe:x", start)),
            }
        )

    frame = Frame(jpeg=JPEG, width=4, height=4, t=0.0)
    bodies = []
    for qs in QUESTION_SETS:
        for text, state, images in [
            ("Proposed action: click 1 2", None, []),
            ("", {"app": "Mail"}, [frame]),
            ("x é 你", {}, []),
        ]:
            seen = capture(qs, text, state, images)
            bodies.append(
                {
                    "questions": [qjson(x) for x in qs],
                    "text": text,
                    "state": state,
                    "images": len(images),
                    "systemone_questions": systemone_questions(qs),
                    **seen,
                }
            )
    data = {
        "prompt": _PROMPT,
        "jpeg": list(JPEG),
        "validation": validation,
        "structured": structured,
        "systemone": systemone,
        "bodies": bodies,
    }
    OUT.write_text(json.dumps(data, ensure_ascii=False, separators=(",", ":")) + "\n", encoding="utf-8")
    print(f"{len(structured)} structured, {len(systemone)} systemone, {len(bodies)} bodies -> {OUT.name}")


if __name__ == "__main__":
    main()
