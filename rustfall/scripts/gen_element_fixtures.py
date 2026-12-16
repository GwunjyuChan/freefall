"""Write the Python brain's element-table parsing as fixtures for Rustfall's
parity tests (crates/rustfall-brain/tests/element_parity.rs).

Run from the repo root after changing src/freefall/elements.py:

    PYTHONPATH=src python3 rustfall/scripts/gen_element_fixtures.py
"""

import json
from pathlib import Path

from freefall.elements import parse_table

OUT = Path(__file__).resolve().parent.parent / "crates" / "rustfall-brain" / "tests" / "fixtures"


def el(n, role="AXButton", x=10, y=10, w=40, h=20, **kw):
    return {"n": n, "role": role, "x": x, "y": y, "w": w, "h": h, **kw}


TABLES = [
    {"table": "t1", "frame_seq": 3, "frame": [1280, 800], "elements": []},
    {
        "table": "t2",
        "frame_seq": 7,
        "frame": [1280, 800],
        "elements": [
            el(1, title="Send"),
            el(2, "AXTextField", 100, 200, 300, 24, placeholder="To", value="ana@example.com"),
            el(3, "AXCheckBox", 5, 5, 10, 10, label="Bold", value="1", enabled=False),
            el(4, "AXStaticText", 0, 0, 1280, 800, value="Inbox"),
            el(5, "AXButton", 1270, 790, 30, 30, title="off frame"),
            el(6, "AXLink", 40, 40, 0, 10, title="no width"),
            el(7, "AXGroup", 600, 400, 2, 2),
            el(8, "AXButton", 20, 20, 5, 5, title="Se\u200bnd­  now\n\tok", help="tip", ancestor="Toolbar"),
            el(9, "AXTextArea", 300, 300, 200, 100, value="x" * 250, dialog="Save changes?"),
            el(10, "AXMenuItem", 10, 10, 40, 20, id="menu-quit", title="Quit \"App\" 'now' \\ ok"),
            el(11, "AXButton\x07", 1, 1, 2, 2, title=123, value=None, enabled=True),
            el(12, "AXPopUpButton", 700, 10, 120, 22, title="Zoom", value="Zoom"),
            el(13, "AXCell", 50, 600, 300, 30, title="名前", value="日本語テキスト" * 12),
        ],
    },
    {"table": "t3", "frame_seq": 0, "frame": [640, 480], "truncated": True, "elements": [el(2, title="A")]},
    {
        "table": "cap",
        "frame_seq": 9,
        "frame": [1000, 1000],
        "elements": [el(i, x=i % 900, y=(i * 3) % 900, w=4, h=4, title=f"b{i}") for i in range(1, 161)],
    },
    {"table": "", "frame_seq": 1, "frame": [10, 10], "elements": []},
    {"table": "x" * 65, "frame_seq": 1, "frame": [10, 10], "elements": []},
    {"table": "a\nb", "frame_seq": 1, "frame": [10, 10], "elements": []},
    {"table": "ok", "frame_seq": -1, "frame": [10, 10], "elements": []},
    {"table": "ok", "frame_seq": True, "frame": [10, 10], "elements": []},
    {"table": "ok", "frame_seq": 1.5, "frame": [10, 10], "elements": []},
    {"table": "ok", "frame_seq": 1, "frame": [10, 0], "elements": []},
    {"table": "ok", "frame_seq": 1, "frame": [10], "elements": []},
    {"table": "ok", "frame_seq": 1, "frame": [10, 2**31], "elements": []},
    {"table": "ok", "frame_seq": 1, "frame": [10, 10], "elements": {}},
    {"table": "ok", "frame_seq": 1, "frame": [10, 10], "elements": [el(1, x=0, y=0, w=1, h=1)] * 301},
    {"table": "ok", "frame_seq": 1, "frame": [10, 10], "elements": ["x"]},
    {"table": "ok", "frame_seq": 1, "frame": [10, 10], "elements": [el(0)]},
    {"table": "ok", "frame_seq": 1, "frame": [10, 10], "elements": [el(1, role="")]},
    {"table": "ok", "frame_seq": 1, "frame": [10, 10], "elements": [el(1, x=1.0)]},
    {"table": "ok", "frame_seq": 1, "frame": [100, 100], "elements": [el(1), el(1)]},
    {"table": "ok", "frame_seq": 1, "frame": [100, 100], "elements": [el(1, role=5)]},
]


def main() -> None:
    cases = []
    for data in TABLES:
        try:
            t = parse_table(data)
        except ValueError as e:
            cases.append({"input": data, "error": str(e)})
            continue
        cases.append(
            {
                "input": data,
                "table": t.table,
                "frame_seq": t.frame_seq,
                "size": [t.width, t.height],
                "truncated": t.truncated,
                "elements": [[n, e] for n, e in t.elements.items()],
                "lines_pixels": t.lines("pixels"),
                "lines_grid": t.lines("norm1000"),
                "lines_3": t.lines("pixels", 3),
                "state": t.state_text(),
                "state_2": t.state_text(2),
            }
        )
    OUT.mkdir(parents=True, exist_ok=True)
    (OUT / "elements.json").write_text(json.dumps(cases, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
