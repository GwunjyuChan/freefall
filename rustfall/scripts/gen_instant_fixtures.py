"""Write the Python brain's instant-command grammar as fixtures for
Rustfall's parity tests (crates/rustfall-brain/tests/instant_parity.rs).

Run from the repo root after changing src/freefall/instant.py:

    PYTHONPATH=src python3 rustfall/scripts/gen_instant_fixtures.py
"""

import json
from pathlib import Path

from freefall import instant

OUT = Path(__file__).resolve().parent.parent / "crates" / "rustfall-brain" / "tests" / "fixtures"

PHRASES = [
    "scroll down",
    "Scroll up",
    "scroll down 5",
    "scroll down by 12 notches",
    "scroll up 31",
    "scroll down 0",
    "scroll down a bit",
    "scroll up a little bit",
    "scroll down a lot",
    "scroll down more",
    "scroll down ５",
    "scroll down a page",
    "scroll up 2 pages",
    "scroll down half a page",
    "go down half of a screen",
    "move up three full pages",
    "scroll down 11 pages",
    "scroll down 10 pages",
    "page down",
    "Page Up",
    "another page",
    "one more page",
    "next screen",
    "another",
    "another one",
    "next tab",
    "previous tab",
    "go to the prev tab",
    "switch to next tab",
    "zoom in",
    "zoom out",
    "find",
    "Find on this page",
    "open the find bar",
    "search this page",
    "abre la barra de búsqueda",
    "buscar en esta página",
    "go back",
    "back",
    "atrás",
    "volver",
    "go forward",
    "forward",
    "adelante",
    "reload",
    "refresh the page",
    "recargar la página",
    "new tab",
    "open a new tab",
    "nueva pestaña",
    "undo",
    "undo that",
    "deshacer",
    "¿deshacer?",
    "search 'undo'",
    "press cmd+shift+t",
    "press the escape key",
    "press enter",
    "press return keys",
    "press a b c d e f",
    "press nonsense",
    "press ctrl + c",
    "press delete",
    "press cmd++",
    "click",
    "double click",
    "double-click",
    "right click here",
    "click it",
    "click the button",
    "type hello",
    'type "hello, world"',
    "type a reply to Anna",
    "type 'x'",
    "type “quoted”",
    "type ''",
    "type hi there and bye",
    "type \u200b",
    "open Safari",
    "open the Notes app",
    "open my Downloads folder",
    "open settings and turn on dark mode",
    "open a new tab",
    "open tab",
    "open it",
    "open example.com",
    "open https://example.com/x?y=1",
    'open "example.com/path"',
    "open ftp://example.com",
    "open com.apple.Safari",
    "open notes.app",
    "open javascript:alert(1)",
    "open Visual Studio Code Insiders Edition",
    "open résumé.pdf",
    "open mailto:ana@example.com?subject=hi",
    "open example.com:８０",
    "open exa_mple.com",
    "please scroll down",
    "hey freefall, scroll down please",
    "can you go back please!",
    "Freefall, zoom in.",
    "again",
    "once more",
    "a little more",
    "tiny bit more",
    "keep scrolling",
    "more",
    "scroll down and click send",
    "",
    "   ",
    "scroll\ndown",
    "what is on my screen",
]

SCROLLS = {"none": None, "recent": (90.0, 0, 360), "stale": (70.0, 0, -360), "zero": (95.0, 0, 0)}
NOW = 100.0


def intent_json(i):
    if i is None:
        return None
    return {
        "kind": i.kind,
        "text": i.text,
        "keys": list(i.keys),
        "dx": i.dx,
        "dy": i.dy,
        "button": i.button,
        "count": i.count,
        "scale": i.scale,
        "pages": i.pages,
    }


def plans(i):
    out = []
    for w, h, p in [(1280, 800, None), (1280, 831, (100, 200)), (1280, 800, (1280, 5)), (0, 800, None)]:
        try:
            out.append({"w": w, "h": h, "pointer": p, "lines": instant.plan(i, w, h, p)})
        except instant.InstantError as e:
            out.append({"w": w, "h": h, "pointer": p, "error": str(e)})
    return out


def main() -> None:
    cases = []
    for text in PHRASES:
        for platform in ("macos", "windows"):
            for name, last in SCROLLS.items():
                if name != "none" and platform != "macos":
                    continue
                i = instant.match(text, last_scroll=last, now=NOW, platform=platform)
                case = {"text": text, "platform": platform, "last_scroll": last, "intent": intent_json(i)}
                if i is not None:
                    case["plans"] = plans(i)
                cases.append(case)
    OUT.mkdir(parents=True, exist_ok=True)
    (OUT / "instant.json").write_text(json.dumps(cases, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
