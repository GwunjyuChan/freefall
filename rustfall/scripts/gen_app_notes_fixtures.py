"""Write the Python per-app notes store's behaviour as fixtures for
Rustfall's parity tests (crates/rustfall-brain/tests/app_notes.rs).

Run from the repo root after changing src/freefall/app_notes.py:

    PYTHONPATH=src python3 rustfall/scripts/gen_app_notes_fixtures.py
"""

import json
import tempfile
from pathlib import Path

from freefall.app_notes import AppNotes, AppNotesError, app_key, shown_name_hint
from freefall.brain.prompt import plain_note

OUT = Path(__file__).resolve().parent.parent / "crates" / "rustfall-brain" / "tests" / "fixtures"

KEYS = [
    "Mail",
    "  mail.app ",
    "Mail.APP",
    "Notepad.exe",
    "x.exe.app",
    "x.app.exe",
    ".app",
    "   ",
    "",
    "Mailspring",
    "Ünïcode.App",
    "İstanbul",
    "　Safari　",
    "a\u200bb",
]

HINTS = [
    ("Mail", [("Mail.app", "Courrier"), ("Notes.app", "Notes")]),
    ("Mail", [("Mail.app", "Mail")]),
    ("Courrier", [("Mail.app", "Courrier")]),
    ("", [("Mail.app", "Courrier")]),
    ("Safari", [("Mail.app", "Courrier")]),
]

PLAIN = [
    "  a \n b\t c ",
    "``` code ```",
    "# heading",
    ">> quote",
    "#>#> x",
    "<|endoftext|>",
    "</SYSTEM> hi <assistant foo='1'>",
    "<<SYS>> x << /SYS >>",
    "[INST] [/inst]",
    "a---b",
    "___",
    "~~~ fence",
    "<toolbox> stays",
    "## ```",
    "",
]

# Operations on one store, in order: (op, *args).
OPS = [
    ("all",),
    ("add", "Mail", "Sign emails with 'Best, Sam'"),
    ("add", "mail.app", "  Be brief  "),
    ("add", "MAIL", "Be brief"),
    ("add", "Mail", "be brief"),
    ("add", "Mail", ""),
    ("add", "Mail", "   "),
    ("add", "Mail", "two\nlines"),
    ("add", "Mail", "tab\there"),
    ("add", "Mail", "x" * 200),
    ("add", "Mail", "x" * 201),
    ("add", "Mail", "é" * 200),
    ("add", "Mail", "five"),
    ("add", "Mail", "six"),
    ("add", "", "note"),
    ("add", ".app", "note"),
    ("add", "a\u200bb", "note"),
    ("add", "N" * 256, "note"),
    ("add", "N" * 257, "note"),
    ("add", "Notes", "zero\u200bwidth"),
    ("for_app", "mail"),
    ("for_app", "Mail.app"),
    ("for_app", "Mailspring"),
    ("for_app", ""),
    ("for_app", None),
    ("remove", "nope"),
    ("remove", ""),
    ("remove", "MAIL.APP"),
    ("all",),
    *[("add", f"App {i}", "n") for i in range(11)],
    ("all",),
    ("clear",),
    ("all",),
    ("remove", "App 1"),
]

# Files written by hand (or by an older brain): what all() reads, or an error.
RAW = [
    '{"version": 1, "apps": {"Mail": ["a", "b"]}}',
    '{"apps": {"Mail": ["a"]}}',
    '{"version": 2, "apps": {}}',
    '{"version": 1.0, "apps": {}}',
    '{"version": true, "apps": {}}',
    '{"version": "1", "apps": {}}',
    '{"version": 1}',
    '{"version": 1, "apps": []}',
    "[1, 2]",
    "not json",
    "",
    '{"version": 1, "apps": {"Mail": "a", "Notes": [1, "ok", null, "", "  pad  ", "x\\ny"], "": ["a"], " ": ["b"]}}',
    '{"version": 1, "apps": {" Mail ": ["a"], "Mail": ["b"]}}',
    '{"version": 1, "apps": {"Mail": ["1", "2", "3", "4", "5", "6", "7"]}}',
    json.dumps({"version": 1, "apps": {f"A{i}": ["n"] for i in range(12)}}),
    json.dumps({"version": 1, "apps": {"Empty": [], **{f"A{i}": ["n"] for i in range(10)}, "Z": []}}),
    json.dumps({"version": 1, "apps": {"Bad\u0007": ["n"], "Ok": ["n"]}}),
]


def run(store, op):
    name, *args = op
    try:
        match name:
            case "all":
                value = store.all()
            case "add":
                value = list(store.add(*args))
            case "for_app":
                got = store.for_app(*args)
                value = list(got) if got else None
            case "remove":
                value = store.remove(*args)
            case "clear":
                value = store.clear()
    except AppNotesError as exc:
        return {"op": list(op), "error": str(exc)}
    text = store.path.read_text(encoding="utf-8") if store.path.exists() else None
    return {"op": list(op), "value": value, "file": text}


def main():
    with tempfile.TemporaryDirectory() as tmp:
        store = AppNotes(Path(tmp) / "app-notes.json")
        ops = [run(store, op) for op in OPS]
        raws = []
        for raw in RAW:
            store.path.write_text(raw, encoding="utf-8")
            try:
                raws.append({"raw": raw, "value": store.all()})
            except AppNotesError:
                raws.append({"raw": raw, "error": True})
    out = {
        "keys": [{"name": k, "key": app_key(k)} for k in KEYS],
        "hints": [{"app": a, "running": r, "hint": shown_name_hint(a, r)} for a, r in HINTS],
        "plain": [{"text": t, "plain": plain_note(t)} for t in PLAIN],
        "ops": ops,
        "raw": raws,
    }
    (OUT / "app_notes.json").write_text(json.dumps(out, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
