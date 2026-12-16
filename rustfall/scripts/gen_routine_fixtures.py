"""Write the Python brain's routine checks as fixtures for Rustfall's parity
tests (crates/rustfall-brain/tests/routine_parity.rs).

Run from the repo root after changing src/freefall/tasks/routines.py:

    PYTHONPATH=src python3 rustfall/scripts/gen_routine_fixtures.py
"""

import json
from pathlib import Path

from freefall.commands import Command, parse_line
from freefall.elements import parse_table
from freefall.tasks.routines import Recording, Routine

OUT = Path(__file__).resolve().parent.parent / "crates" / "rustfall-brain" / "tests" / "fixtures"

PRESS = {"action": "press", "role": "AXButton", "label": "Compose"}
TYPE = {"action": "type", "role": "AXSearchField", "label": "Search", "word": 2}

ROUTINES = [
    {"request": "search Jev", "target": "Mail", "steps": [PRESS, TYPE, {"action": "plan"}]},
    {"request": "search Jev", "target": "Mail", "steps": [PRESS]},
    {"request": "search Jev", "target": "Mail", "steps": []},
    {"request": "search Jev", "target": "Mail", "steps": [PRESS] * 41},
    {"request": "search Jev", "target": "Mail", "steps": [PRESS], "extra": 1},
    {"request": "", "target": "Mail", "steps": [PRESS]},
    {"request": "enter my password", "target": "Mail", "steps": [PRESS]},
    {"request": "search Jev", "target": "Mail\n", "steps": [PRESS]},
    {"request": "search Jev", "target": "Mail", "steps": [{**PRESS, "role": "AXGroup"}]},
    {"request": "search Jev", "target": "Mail", "steps": [{**PRESS, "action": "drag"}]},
    {"request": "search Jev", "target": "Mail", "steps": [{**PRESS, "label": ""}]},
    {"request": "search Jev", "target": "Mail", "steps": [{**PRESS, "word": 1}]},
    {"request": "search Jev", "target": "Mail", "steps": [{**PRESS, "x": 1}]},
    {"request": "search Jev", "target": "Mail", "steps": [{**TYPE, "word": 3}]},
    {"request": "search Jev", "target": "Mail", "steps": [{**TYPE, "word": 1.0}]},
    {"request": "search Jev", "target": "Mail", "steps": [{**TYPE, "word": True}]},
    {"request": "search 42", "target": "Mail", "steps": [{**TYPE, "word": 2}]},
    {"request": "search Jev", "target": "Mail", "steps": [{**TYPE, "role": "AXTextField", "label": "To"}]},
    {"request": "search Jev", "target": "Mail", "steps": [{**TYPE, "role": "AXTextField", "label": "Search mail"}]},
    {"request": "search Jev", "target": "Mail", "steps": [{**TYPE, "label": "Password"}]},
    {"request": "search Jev", "target": "Mail", "steps": ["press"]},
    {"request": "search Jev", "target": "Mail", "steps": [{"action": "plan", "role": "AXButton", "label": "Go"}]},
    {"request": "search Jev", "target": "Mail", "steps": [{**PRESS, "label": "ghp_" + "a" * 36}]},
]


def el(n, role, title, **kw):
    return {"n": n, "role": role, "x": 10 * n, "y": 10, "w": 8, "h": 8, "title": title, **kw}


TABLE = {
    "table": "t1",
    "frame_seq": 4,
    "frame": [400, 300],
    "elements": [
        el(1, "AXButton", "Compose"),
        el(2, "AXSearchField", "Search"),
        el(3, "AXButton", "Send"),
        el(4, "AXButton", "Send"),
        el(5, "AXButton", "Archive", enabled=False),
        el(6, "AXButton", "Delete", dialog="Delete all?"),
        el(7, "AXCheckBox", "Bold"),
    ],
}
STEPS = [
    PRESS,
    TYPE,
    {"action": "press", "role": "AXButton", "label": "Send"},
    {"action": "press", "role": "AXButton", "label": "Archive"},
    {"action": "press", "role": "AXButton", "label": "Delete"},
    {"action": "focus", "role": "AXCheckBox", "label": "Bold"},
    {"action": "press", "role": "AXButton", "label": "Missing"},
    {"action": "plan"},
]

# Lines the client acknowledged, in order, with the element under a pixel click.
RECORDINGS = [
    {"request": "search Jev", "lines": ["press #1", 'type #2 "Jev"', "click 75 14"], "hits": [None, None, 7]},
    {"request": "search Jev", "lines": ["press #1", 'type "Jev"'], "hits": [None, None]},
    {"request": "search Jev", "lines": ['type #2 "Bob"'], "hits": [None]},
    {
        "request": "search Jev",
        "lines": ["click 15 14 right", "scroll 5 5 0 40", "press cmd+f"],
        "hits": [1, None, None],
    },
    {"request": "search Jev", "lines": ['say "hi"', "click 65 14"], "hits": [None, 6]},
    {"request": "search Jev", "lines": ["press #1"] * 41, "hits": [None] * 41},
    {"request": "my password please", "lines": ["press #1"], "hits": [None]},
    {"request": "search Jev", "lines": ["focus #7", "double 75 14"], "hits": [None, 7]},
]


def main() -> None:
    table = parse_table(TABLE)
    routines = []
    for data in ROUTINES:
        try:
            r = Routine.read(data)
            routines.append({"input": data, "payload": r.payload()})
        except ValueError as e:
            routines.append({"input": data, "error": str(e)})
    resolved = []
    for step in STEPS:
        r = Routine.read({"request": "search Jev", "target": "Mail", "steps": [step]})
        cmd = r.steps[0].resolve(table, r.request)
        resolved.append({"step": step, "line": cmd.raw if cmd else None})
    recordings = []
    for case in RECORDINGS:
        rec = Recording(case["request"], "Mail")
        for line, hit in zip(case["lines"], case["hits"]):
            cmd = parse_line(line, width=400, height=300, elements=table)
            assert isinstance(cmd, Command), line
            rec.acknowledge(cmd, table.get(hit) if hit else None)
        cand = rec.candidate("done")
        recordings.append(
            {
                **case,
                "eligible": rec.eligible,
                "steps": [s.payload() for s in rec.steps],
                "candidate": cand.payload() if cand else None,
            }
        )
    data = {"table": TABLE, "routines": routines, "resolved": resolved, "recordings": recordings}
    OUT.mkdir(parents=True, exist_ok=True)
    (OUT / "routines.json").write_text(json.dumps(data, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
