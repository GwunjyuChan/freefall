"""Write the Python line parser's results as fixtures for Rustfall's parity
test (crates/rustfall-brain/tests/commands_parity.rs).

The corpus is every command-like string literal in the Python tests plus
seeded mutations of them (case, numbers, prefixes, quotes, cut-offs, stray
tokens), parsed one line at a time and as whole streamed replies, in pixels
and on the 0-1000 grid, with and without an element table, as a macOS and a
Windows brain. The output is deterministic: CI regenerates it and fails when
it changed.

Run from the repo root after changing src/freefall/commands.py, draw.py or
act/keys.py:

    PYTHONPATH=src python3 rustfall/scripts/gen_command_fixtures.py
"""

import ast
import json
import random
import types
from pathlib import Path

import freefall.act.keys as keys
from freefall import commands, draw
from freefall.commands import Command, LineParser, parse_line

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "rustfall" / "crates" / "rustfall-brain" / "tests" / "fixtures" / "commands.json"
SEED = 20261216
MAX_LINES = 4000
MAX_REPLIES = 300

# The element table the corpus sees (when a case has one).
ELEMENTS = {
    1: {"role": "button", "title": "Save"},
    2: {"role": "text field", "label": "Name", "enabled": False},
    3: {"role": "link", "title": "  ", "placeholder": "Search", "frame": [10, 20, 30, 40]},
    7: {"role": "checkbox", "help": "Remember me"},
    42: {"role": "menu item", "id": "file-open"},
}


class Table:
    table = "t-7"

    def get(self, n):
        return ELEMENTS.get(n)


VERB_WORDS = sorted(commands.VERBS | set(commands.VERB_ALIASES) | {"ink", "Click", "Type", "Box", "Answer", "Step"})

HANDWRITTEN = [
    "click 10 20",
    "click 10, 20 right x2",
    "click(10, 20)",
    "- click 640 400",
    '1. type "hello"',
    "`press cmd+shift+t`",
    "press cmd++",
    "press delete",
    "press ctrl+alt+delete",
    "hold shift",
    "release shift",
    "drag 1 2 300 400",
    "scroll 640 400 0 -5",
    "wait 500",
    "wait 20000",
    "inspect 0 0 100 100",
    "copy 0 0 4 4",
    'say "Done!"',
    'done "all set"',
    'note "remember the tab"',
    "task 3",
    'point 10 20 "here"',
    "point #1",
    'point #2 "the name field"',
    "press #1",
    "click #2",
    'type #2 "Ada"',
    "focus #42",
    "focus #9",
    'open "https://example.com"',
    'open "javascript:alert(1)"',
    'open "file:///etc/passwd"',
    'open "mailto:a@example.com?subject=hi"',
    "open Safari",
    'box 10 20 30 40 "Save" red keep',
    'box #1 "here" @save color=#ff8800',
    "highlight 0 0 1280 800",
    "circle 640 400 50 width=4",
    "ellipse 1 1 10 10 colour=teal",
    "line 0 0 10 10 width=30",
    'arrow 100 100 200 200 "go" straight',
    "arrow #3",
    "stroke 1 1 5 5 9 9 speed=fast",
    "pen 100 100 10 0 0 10 speed=slow",
    "marker 100 100 5 5 color=#ffff0020",
    'step 1 100 100 "Open" icon=star.fill',
    "step 100 1 1",
    "step 2 #7",
    'label 10 10 "Name"',
    'label 10 10 "Enter your password here"',
    'card 300 300 "Line one\\nLine two [docs](https://x.y) <https://a.b>"',
    'text 5 5 "plain" icon=apple.logo',
    'answer "# Heading\\n- item"',
    "answer: The menu is at the top",
    "answer The menu is at the top",
    "Answer the question first",
    'answer #1 "Here"',
    'answer 10 20 "There" icon=info.circle',
    "erase @save",
    "erase 1 2 3 4",
    "erase @a keep",
    "clear",
    "ink clear",
    "ink box 1 2 3 4",
    "ink banana",
    "Label the field",
    "Step 1: open it",
    "Click the Save button",
    "Type the query into the box",
    "rect 1 2 3 4",
    "oval 1 2 3 4",
    'callout 1 2 "hi"',
    "badge 3 1 1",
    "hover 5 5",
    "doubleclick 5 5",
    "rightclick 5 5",
    "key enter",
    "sleep 100",
    "finish",
    'write "x"',
    "// comment",
    "# heading",
    "```",
    "```bash",
    "```click 1 2```",
    "click 1e3 2",
    "click 2.5 3.5",
    "click -1 5",
    "click 99999999999 1",
    'type "unterminated',
    'box 1 2 3 4 "never closes',
    "say “smart quotes”",
    "type '‘single’'",
    'label 1 1 "Café 你好"',
    'label 1 1 "zero\u200bwidth"',
    "click\t10\t20",
    "click \u0661\u0662 \u0663\u0664",
    "press #\u0661",
    "box \U0001d7d9 2 3 4",
]

MUTATORS = []


def mutator(f):
    MUTATORS.append(f)
    return f


@mutator
def m_case(s, r):
    i = s.find(" ")
    head = s if i < 0 else s[:i]
    return (head.capitalize() if r.random() < 0.5 else head.upper()) + ("" if i < 0 else s[i:])


@mutator
def m_number(s, r):
    toks = s.split(" ")
    idx = [i for i, t in enumerate(toks) if t.lstrip("-").replace(".", "", 1).isdigit()]
    if not idx:
        return s
    i = r.choice(idx)
    toks[i] = r.choice(["0", "-1", "1", "999", "1000", "1001", "1279", "1280", "799", "800", "2.5", "0.5", "-0", "7"])
    return " ".join(toks)


@mutator
def m_prefix(s, r):
    return r.choice(["- ", "* ", "> ", "1. ", "2) ", "`", "  ", "• ", "-- "]) + s


@mutator
def m_suffix(s, r):
    return s + r.choice(["`", " ", ";", " keep", " @x", " red", " #1", ' "tail"', " ,", " 5", " width=3"])


@mutator
def m_cut(s, r):
    return s[: r.randrange(1, max(2, len(s)))] if s else s


@mutator
def m_commas(s, r):
    return s.replace(" ", ", ", r.randrange(1, 4))


@mutator
def m_call(s, r):
    i = s.find(" ")
    return s if i < 0 else f"{s[:i]}({s[i + 1 :].replace(' ', ', ')})"


@mutator
def m_verb(s, r):
    i = s.find(" ")
    return r.choice(VERB_WORDS) + ("" if i < 0 else s[i:])


@mutator
def m_quotes(s, r):
    return s.replace('"', r.choice(["'", "“", "”", ""]), r.randrange(1, 3))


@mutator
def m_unicode(s, r):
    return s + r.choice([" é", " 你", " \U0001f642", " ", "\u200b", "\x1f", " \t", " ١"])


@mutator
def m_space(s, r):
    i = s.find(" ")
    if i < 0:
        return s
    sp = r.choice(["\x1c", "\x1f", "\u3000", "\u00a0", "\t", "\u2028", "\x0b", ", "])
    return s[:i] + sp + s[i + 1 :]


def literals() -> list[str]:
    """Command-like string literals from the Python tests."""
    seen: dict[str, None] = {}
    words = set(VERB_WORDS) | {"ink"}
    for path in sorted((ROOT / "tests").glob("test_*.py")):
        try:
            tree = ast.parse(path.read_text(encoding="utf-8"))
        except SyntaxError:
            continue
        for node in ast.walk(tree):
            if isinstance(node, ast.Constant) and isinstance(node.value, str):
                for line in node.value.split("\n"):
                    s = commands._clean(line)
                    head = s.split(" ", 1)[0].split("(", 1)[0].lower()
                    if 0 < len(line) <= 300 and head in words:
                        seen.setdefault(line, None)
    return list(seen)


def encode(p) -> dict | None:
    if p is None:
        return None
    if isinstance(p, Command):
        return {"verb": p.verb, "args": p.args, "raw": p.raw, "index": p.index, "source": p.source}
    return {"rejected": p.reason, "raw": p.raw, "index": p.index}


def set_host(windows: bool) -> None:
    keys.sys = types.SimpleNamespace(platform="win32" if windows else "darwin")


SIZES = [(1280, 800), (800, 600), (3024, 1964), (1, 1), (None, None)]


def main() -> None:
    r = random.Random(SEED)
    base = HANDWRITTEN + literals()
    lines = list(base)
    while len(lines) < MAX_LINES:
        s = r.choice(base)
        for _ in range(r.randrange(1, 3)):
            s = r.choice(MUTATORS)(s, r)
        lines.append(s)
    lines = list(dict.fromkeys(lines))[:MAX_LINES]

    cases = []
    for i, line in enumerate(lines):
        w, h = SIZES[0] if i < len(HANDWRITTEN) else r.choice(SIZES)
        table = i % 3 == 0
        windows = i % 5 == 0
        set_host(windows)
        res = parse_line(line, width=w, height=h, index=i % 7, elements=Table() if table else None)
        cases.append(
            {
                "line": line,
                "index": i % 7,
                "width": w,
                "height": h,
                "table": table,
                "windows": windows,
                "out": encode(res),
            }
        )

    replies = []
    for i in range(MAX_REPLIES):
        n = r.randrange(1, 8)
        parts = r.sample(lines, n)
        if r.random() < 0.3:
            parts.insert(r.randrange(len(parts) + 1), "Let me look at the screen first.")
        if r.random() < 0.3:
            parts = ["```" + r.choice(["", "text", "bash", "click 1 2"])] + parts + ["```"]
        text = "\n".join(parts) + ("\n" if r.random() < 0.5 else "")
        space = commands.NORM1000 if i % 2 else commands.PIXELS
        w, h = r.choice(SIZES[:4]) if space == commands.NORM1000 else r.choice(SIZES)
        table = i % 3 == 0
        windows = i % 4 == 0
        set_host(windows)
        p = LineParser(width=w, height=h, space=space, elements=Table() if table else None)
        # Stream in random chunks, like a model does.
        out = []
        k = 0
        while k < len(text):
            step = r.randrange(1, 40)
            out += p.feed(text[k : k + step])
            k += step
        out += p.flush()
        replies.append(
            {
                "text": text,
                "space": space,
                "width": w,
                "height": h,
                "table": table,
                "windows": windows,
                "out": [encode(x) for x in out],
                "prose": p.prose,
            }
        )
    set_host(False)

    data = {
        "elements": {str(k): v for k, v in ELEMENTS.items()},
        "table_id": Table.table,
        "lines": cases,
        "replies": replies,
    }
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(data, ensure_ascii=False, separators=(",", ":")) + "\n", encoding="utf-8")
    print(f"{len(cases)} lines, {len(replies)} replies -> {OUT.relative_to(ROOT)} ({OUT.stat().st_size // 1024} KB)")


if __name__ == "__main__":
    assert draw.DRAW_VERBS  # the corpus covers draw lines too
    main()
