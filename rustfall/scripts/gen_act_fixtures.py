"""Write the Python input planner's results as fixtures for Rustfall's parity
test (crates/rustfall-brain/tests/act_parity.rs).

Every command the command fixtures parse to, plus seeded hold/release, scroll,
typing and key combos, planned as OS events (act/events.py) under several held
keys and buttons, with and without a display mapping (act/mapping.py). Also
global <-> screenshot points on a few displays. Deterministic: CI regenerates
it and fails when it changed.

Run from the repo root after `make rustfall-fixtures` wrote commands.json:

    PYTHONPATH=src python3 rustfall/scripts/gen_act_fixtures.py
"""

import json
import random
from copy import deepcopy
from pathlib import Path

from freefall.act.events import HeldState, plan_events
from freefall.act.executor import INPUT_VERBS
from freefall.act.keys import KEY_CODES, MODIFIER_FLAGS
from freefall.act.mapping import Mapping
from freefall.commands import Command
from freefall.types import DisplayGeometry, Frame

ROOT = Path(__file__).resolve().parents[2]
FIXTURES = ROOT / "rustfall" / "crates" / "rustfall-brain" / "tests" / "fixtures"
SEED = 20261217

DISPLAYS = [
    None,
    [1, 0.0, 0.0, 1512.0, 982.0, 2.0],
    [2, -1920.0, -300.5, 1920.0, 1080.0, 1.0],
    [3, 1512.0, 0.0, 2560.0, 1440.0, 2.0],
]
HELD = [
    [[], None],
    [["shift"], None],
    [["cmd", "option"], None],
    [["a"], "left"],
    [[], "right"],
]


def frame(width, height, display):
    d = DisplayGeometry(*display) if display else None
    return Frame(b"", width, height, 0.0, display=d)


def event(e):
    # kind, x, y, button, click_state, keycode, key, flags, text, dx, dy, ms, describe()
    return [
        e.kind,
        e.x,
        e.y,
        e.button,
        e.click_state,
        e.keycode,
        e.key,
        e.flags,
        e.text,
        e.dx,
        e.dy,
        e.ms,
        e.describe(),
    ]


def extra_commands(rng):
    keys = sorted(KEY_CODES)
    mods = sorted(MODIFIER_FLAGS)
    out = []
    for _ in range(150):
        combo = rng.sample(mods, rng.randint(0, 3)) + rng.sample(keys, rng.randint(0, 2))
        out.append({"verb": "press", "args": {"keys": combo}})
    for k in mods + rng.sample(keys, 20) + ["mouse", "all"]:
        out.append(
            {"verb": "hold", "args": {"key": k, **({"button": "right"} if k == "mouse" and rng.random() < 0.5 else {})}}
        )
        out.append({"verb": "release", "args": {"key": k}})
    for _ in range(80):
        dx, dy = (
            rng.choice([0, 1, -1, 19, 20, 21, 60, -60, 100, -100, 3000]),
            rng.choice([0, 20, -20, 39, 41, 59, 60, 61, -300]),
        )
        out.append(
            {"verb": "scroll", "args": {"x": rng.randint(-5, 1400), "y": rng.randint(-5, 900), "dx": dx, "dy": dy}}
        )
    alphabet = "aé漢😀 \n\t\"'\\-"
    for n in (0, 1, 19, 20, 21, 39, 40, 41, 45, 60):
        out.append({"verb": "type", "args": {"text": "".join(rng.choice(alphabet) for _ in range(n))}})
    for _ in range(40):
        out.append({"verb": "drag", "args": {k: rng.randint(-10, 1300) for k in ("x1", "y1", "x2", "y2")}})
        out.append(
            {
                "verb": "click",
                "args": {
                    "x": rng.randint(0, 1279),
                    "y": rng.randint(0, 799),
                    "button": rng.choice(["left", "right", "middle"]),
                    "count": rng.randint(1, 3),
                },
            }
        )
        out.append({"verb": "move", "args": {"x": rng.uniform(-3, 1300), "y": rng.uniform(-3, 900)}})
    return out


def main():
    rng = random.Random(SEED)
    lines = json.loads((FIXTURES / "commands.json").read_text())["lines"]
    seen, cmds = set(), []
    for case in lines:
        out = case["out"]
        if not out or "verb" not in out:
            continue
        key = json.dumps([out["verb"], out["args"]], sort_keys=True)
        if key not in seen and (out["verb"] in INPUT_VERBS or len(seen) % 25 == 0):
            seen.add(key)
            cmds.append({"verb": out["verb"], "args": out["args"]})
    cmds += extra_commands(rng)
    cases = []
    for i, c in enumerate(cmds):
        cmd = Command(c["verb"], deepcopy(c["args"]), c["verb"], 0)
        for display, (keys, button) in ((DISPLAYS[i % 4], HELD[i % 5]), (DISPLAYS[(i + 1) % 4], HELD[(i + 2) % 5])):
            held = HeldState(list(keys), button)
            mapping = Mapping.for_frame(frame(1280, 800, display)) if (i + len(keys)) % 7 else None
            try:
                evs = [event(e) for e in plan_events(cmd, mapping, held)]
                err = None
            except Exception as exc:  # noqa: BLE001 - the error kind is the result
                evs, err = None, type(exc).__name__
            cases.append(
                {
                    "cmd": c,
                    "display": display,
                    "mapped": mapping is not None,
                    "held": [keys, button],
                    "events": evs,
                    "error": err,
                    "held_after": [held.keys, held.button],
                    "held_describe": held.describe(),
                    "held_flags": held.flags,
                }
            )
    points = []
    for display in DISPLAYS:
        for w, h in ((1280, 800), (1280, 831), (1000, 1000), (7, 3)):
            m = Mapping.for_frame(frame(w, h, display))
            for _ in range(60):
                x, y = rng.uniform(-50, w + 50), rng.uniform(-50, h + 50)
                gx, gy = rng.uniform(-2500, 4500), rng.uniform(-500, 1600)
                points.append(
                    {
                        "display": display,
                        "size": [w, h],
                        "xy": [x, y],
                        "global": m.to_global(x, y),
                        "gxy": [gx, gy],
                        "shot": m.to_shot(gx, gy),
                        "back": m.to_shot(*m.to_global(x, y)),
                    }
                )
    out = FIXTURES / "act.json"
    out.write_text(json.dumps({"cases": cases, "points": points}, ensure_ascii=False, separators=(",", ":")) + "\n")
    print(f"{len(cases)} cases, {len(points)} points -> {out.name}")


if __name__ == "__main__":
    main()
