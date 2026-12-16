"""Write the Python brain's planner prompts as fixtures for Rustfall's parity
tests (crates/rustfall-brain/tests/prompt_parity.rs).

Run from the repo root after changing src/freefall/brain/prompt.py:

    PYTHONPATH=src python3 rustfall/scripts/gen_prompt_fixtures.py
"""

import json
from pathlib import Path

from freefall.brain.prompt import build_context, system_prompt
from freefall.types import Frame

OUT = Path(__file__).resolve().parent.parent / "crates" / "rustfall-brain" / "tests" / "fixtures"

CASES = [
    {"platform": "macos", "space": "pixels", "language": "", "app_client": False, "draw": True},
    {"platform": "macos", "space": "norm1000", "language": "es", "app_client": False, "draw": True},
    {"platform": "macos", "space": "pixels", "language": "", "app_client": True, "draw": True},
    {"platform": "windows", "space": "pixels", "language": "zh", "app_client": False, "draw": True},
    {"platform": "linux", "space": "norm1000", "language": "", "app_client": False, "draw": False},
    {"platform": "linux", "space": "pixels", "language": "pt-BR", "app_client": False, "draw": True},
]

CONTEXTS = [
    {"task": "open settings", "turn": 1, "max_turns": 6, "confirmed": [], "space": "pixels", "dry_run": True},
    {
        "task": "打开设置",
        "turn": 3,
        "max_turns": 6,
        "confirmed": [f"click {i} {i}" for i in range(14)],
        "space": "norm1000",
        "dry_run": True,
    },
    {"task": "x", "turn": 2, "max_turns": 10, "confirmed": ["press cmd+l"], "space": "pixels", "dry_run": False},
]


def main() -> None:
    OUT.mkdir(parents=True, exist_ok=True)
    prompts = []
    for c in CASES:
        text = system_prompt(
            c["space"], platform=c["platform"], language=c["language"], app_client=c["app_client"], draw=c["draw"]
        )
        prompts.append({**c, "prompt": text})
    contexts = []
    frame = Frame(jpeg=b"", width=1280, height=800, t=0.0)
    for c in CONTEXTS:
        text = build_context(
            task=c["task"],
            frame=frame,
            turn=c["turn"],
            max_turns=c["max_turns"],
            held="none",
            confirmed=c["confirmed"],
            feedback=[],
            dry_run=c["dry_run"],
            space=c["space"],
        )
        contexts.append({**c, "context": text})
    data = {"prompts": prompts, "contexts": contexts}
    (OUT / "prompts.json").write_text(json.dumps(data, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
