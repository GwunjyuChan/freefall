"""The Mac app's Chinese texts (app/Sources/FreefallCore/UICatalog.swift).

The app writes its texts in English and shows them through `L("...")`, which
looks them up in UICatalog (UIText.swift). Every literal shown that way must
have a catalog entry, or it would stay English in Chinese. No Swift needed:
this reads the sources the way the app's lookup reads the catalog.
"""

from __future__ import annotations

import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SOURCES = ROOT / "app/Sources"
CATALOG = SOURCES / "FreefallCore/UICatalog.swift"
# Folders with views and AppKit texts. FreefallCore's own strings reach the
# screen through `L(variable)` and have entries written by hand.
UI_DIRS = [SOURCES / "FreefallApp", SOURCES / "FreefallClient/UI"]
HOLE = "\x00"  # an interpolation in a literal: any value

ENTRY = re.compile(r'^\s*\("((?:[^"\\]|\\.)*)", "((?:[^"\\]|\\.)*)"\),\s*$')


def unescape(s: str) -> str:
    return re.sub(r"\\(.)", lambda m: {"n": "\n", "t": "\t"}.get(m.group(1), m.group(1)), s)


def catalog() -> list[tuple[str, str]]:
    out = []
    for line in CATALOG.read_text(encoding="utf-8").splitlines():
        m = ENTRY.match(line)
        if m:
            out.append((unescape(m.group(1)), unescape(m.group(2))))
    return out


def string_end(src: str, i: int) -> int:
    """Index after the string literal starting at src[i] == '"'."""
    j = i + 1
    while src[j] != '"':
        if src.startswith("\\(", j):
            j = paren_end(src, j + 1)
            continue
        j += 2 if src[j] == "\\" else 1
    return j + 1


def paren_end(src: str, i: int) -> int:
    depth = 0
    while True:
        c = src[i]
        if c == '"':
            i = string_end(src, i)
            continue
        if c == "(":
            depth += 1
        elif c == ")":
            depth -= 1
            if depth == 0:
                return i + 1
        i += 1


def literal_text(lit: str) -> str:
    """A Swift literal's text with each interpolation as HOLE."""
    body, out, i = lit[1:-1], "", 0
    while i < len(body):
        if body.startswith("\\(", i):
            i = paren_end(body, i + 1)
            out += HOLE
        elif body.startswith("\\u{", i):
            end = body.index("}", i)
            out += chr(int(body[i + 3 : end], 16))
            i = end + 1
        elif body[i] == "\\":
            out += {"n": "\n", "t": "\t"}.get(body[i + 1], body[i + 1])
            i += 2
        else:
            out += body[i]
            i += 1
    return out


# Call sites whose first literal is shown through L: L itself, and the
# onboarding helpers and headers that translate what they are given.
CALLS = re.compile(
    r'(?<![\w.])(?:L|FormHeader)\(\s*"|\.ob(?:Control|Label)\(\s*"|SectionHeader\(text: "'
    r'|(?<![\w.])hint: "|OBSwitch\(title: "|onText: "|offText: "'
)


def shown_literals() -> list[tuple[str, str]]:
    found = []
    for folder in UI_DIRS:
        for path in sorted(folder.rglob("*.swift")):
            src = path.read_text(encoding="utf-8")
            for m in CALLS.finditer(src):
                start = m.end() - 1
                line_start = src.rfind("\n", 0, start) + 1
                if "//" in src[line_start:start]:
                    continue
                end = string_end(src, start)
                text = literal_text(src[start:end])
                # "a" + "b" is one text; "a" + value ends in a value.
                while (plus := re.match(r"\s*\+\s*", src[end:])) is not None:
                    nxt = end + plus.end()
                    if src[nxt] != '"':
                        text += HOLE
                        break
                    end = string_end(src, nxt)
                    text += literal_text(src[nxt:end])
                if re.search(r"[A-Za-z]{2}", text.replace(HOLE, "")):
                    where = f"{path.relative_to(ROOT)}:{src.count(chr(10), 0, start) + 1}"
                    found.append((text, where))
    return found


def parts(en: str) -> tuple[list[str], list[bool]]:
    pieces, kinds = re.split(r"\{#?\}", en), [p == "{#}" for p in re.findall(r"\{#?\}", en)]
    return pieces, kinds


def matches(template: str, text: str) -> bool:
    """`text` (HOLE = any value) fits `template`, as UIText.Template.match."""
    pieces, numeric = parts(template)
    if len(pieces) == 1:
        return template == text
    pattern = "".join(
        re.escape(p) + ("" if k >= len(numeric) else (r"(?:\x00|[0-9.,:+%-]+)" if numeric[k] else r".+?"))
        for k, p in enumerate(pieces)
    )
    return re.fullmatch(pattern, text, re.S) is not None


def test_every_shown_literal_has_a_chinese_text():
    entries = catalog()
    exact = {en for en, _ in entries}
    templates = [en for en, _ in entries if "{}" in en or "{#}" in en]
    missing = sorted(
        {
            f"{where}: {text.replace(HOLE, '{}')!r}"
            for text, where in shown_literals()
            if text not in exact and not any(matches(t, text) for t in templates)
        }
    )
    assert not missing, "add these to UICatalog.swift:\n" + "\n".join(missing)


def test_catalog_entries_are_unique_and_keep_their_placeholders():
    entries = catalog()
    assert len(entries) > 500, "UICatalog.swift was not read"
    seen: dict[str, str] = {}
    for en, zh in entries:
        assert en not in seen, f"twice: {en!r}"
        seen[en] = zh
        holes = len(re.findall(r"\{#?\}", en))
        named = [int(n) for n in re.findall(r"\{(\d+)\}", zh)]
        if named:
            assert sorted(named) == list(range(1, holes + 1)), (en, zh)
        else:
            assert zh.count("{}") == holes, (en, zh)
        assert (
            zh.strip() and zh != en or en in {"Live", "Esc Esc", "Control", "Option", "Shift", "Command", "{} → {}"}
        ), en


def test_matching_follows_the_app():
    assert matches("Paste your {} key", "Paste your OpenAI key")
    assert matches("Paste your {} key", f"Paste your {HOLE} key")
    assert matches("{#} s", "3.5 s") and not matches("{#} s", "Press Cmd s")
    assert not matches("Paste your {} key", "Paste your  key".replace("  ", " "))


def test_views_show_english_literals_only_through_l():
    """A literal handed straight to Text, Button and friends would skip the
    lookup: those take `L("...")` (or `verbatim:` for names)."""
    direct = re.compile(
        r'(?<![\w.])(?:Text|Button|Toggle|Label|LabeledContent|Section|TextField|Picker|Link|Menu)\("([^"\\]*)"'
        r'|\.(?:help|accessibilityLabel|accessibilityHint)\("([^"\\]*)"'
    )
    allowed = {"", "Freefall", "FixtureApp"}
    bad = []
    for folder in UI_DIRS:
        for path in sorted(folder.rglob("*.swift")):
            for n, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
                if line.strip().startswith("//"):
                    continue
                for m in direct.finditer(line):
                    text = m.group(1) if m.group(1) is not None else m.group(2)
                    if text not in allowed and re.search(r"[A-Za-z]{2}", text):
                        bad.append(f"{path.relative_to(ROOT)}:{n}: {line.strip()}")
    assert not bad, "wrap these in L(...):\n" + "\n".join(bad)
