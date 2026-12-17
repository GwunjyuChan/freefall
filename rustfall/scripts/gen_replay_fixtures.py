"""Write the replay parity fixtures for Rustfall
(crates/rustfall/tests/fixtures/replay.json): run logs (JSONL) and what
`freefall replay` prints for each, on stdout and stderr, with its exit code.

Each case is a folder of files (hex bytes, with modification times) and the
argument replay gets, run from inside that folder.

Run from the repo root after changing cmd_replay, telemetry.iter_run or
clock.timing_table:
    .venv/bin/python rustfall/scripts/gen_replay_fixtures.py
"""

from __future__ import annotations

import argparse
import contextlib
import io
import json
import os
import sys
import tempfile
from pathlib import Path

from freefall.cli import cmd_replay

OUT = Path(__file__).resolve().parent.parent / "crates" / "rustfall" / "tests" / "fixtures" / "replay.json"


def rec(**fields) -> str:
    return json.dumps(fields)


def lines(*records: str, end: str = "\n") -> bytes:
    return ("\n".join(records) + end).encode()


FULL = lines(
    rec(t=0.0, type="session", provider="ollama:qwen2.5vl:7b", decider="local", live=False),
    rec(t=0.0012, type="task_start", task_id=1, mode="drive"),
    rec(t=0.25, type="turn", turn=1, frame_seq=3),
    rec(t=1.5, type="turn_done", turn=1, text='CLICK 10 20\r\n\n  \nTYPE "héllo"\u2028DONE\x1cx'),
    rec(
        t=1.6,
        type="timing",
        turn=1,
        index=0,
        command="click 10 20",
        frame_t=0.2,
        request_t=0.25,
        headers_t=0.4,
        line_start_t=1.1,
        line_done_t=1.2,
        dispatched_t=1.2125,
        app_response_t=1.3,
        feedback_t=None,
        extra={"x": 1},
    ),
    rec(
        t=1.7,
        type="timing",
        turn=1,
        index=12,
        command="type 'a very long text that will not fit in the column'",
        frame_t=0.2,
        request_t=0.25,
        line_start_t=1.1005,
        line_done_t=1.2,
    ),
    rec(t=1.8, type="timing", turn=2, index=1, command="按 回车", dispatched_t=2.0),
    rec(t=12345.6789, type="turn", turn=2, frame_seq=10),
    rec(t=99.0, type="run_done", status="done", summary="opened notes"),
    rec(t=100, type="run_done", status="stopped", summary=None),
    rec(t=101, type="run_done", status="failed"),
    rec(t=1, type="something_new", note="ignored"),
)

CASES = [
    ("full run", {"run.jsonl": FULL}, "run.jsonl"),
    (
        "bom and blank lines",
        {
            "r.jsonl": b"\xef\xbb\xbf"
            + lines(
                rec(t=0, type="session", provider=None, decider="fake", live=True),
                "",
                "   ",
                rec(t=2.0004999, type="run_done", status="done", summary=""),
            )
        },
        "r.jsonl",
    ),
    ("no events", {"empty.jsonl": b""}, "empty.jsonl"),
    (
        "cut last record",
        {"r.jsonl": lines(rec(t=0.5, type="turn", turn=1, frame_seq=1)) + b'{"t": 1, "type": "tu'},
        "r.jsonl",
    ),
    (
        "cut character",
        {"r.jsonl": lines(rec(t=0.5, type="turn", turn=1, frame_seq=1)) + '{"type": "x", "s": "é'.encode()[:-1]},
        "r.jsonl",
    ),
    ("only a cut record", {"r.jsonl": b'{"t": 1, "ty'}, "r.jsonl"),
    (
        "bad record inside",
        {
            "r.jsonl": lines(
                rec(t=0, type="turn", turn=1, frame_seq=1), "{nope", rec(t=1, type="run_done", status="done")
            )
        },
        "r.jsonl",
    ),
    ("not an event", {"r.jsonl": lines(rec(t=0, type="turn", turn=1, frame_seq=1), "[1, 2]")}, "r.jsonl"),
    ("type not a string", {"r.jsonl": lines(rec(t=0, type=5))}, "r.jsonl"),
    ("bad UTF-8 inside", {"r.jsonl": b'{"type": "x\xff"}\n' + lines(rec(t=0, type="x"))}, "r.jsonl"),
    (
        "newest in a folder",
        {
            "runs/old.jsonl": lines(rec(t=0, type="run_done", status="old")),
            "runs/new.jsonl": lines(rec(t=0, type="run_done", status="new")),
            "runs/notes.txt": b"not a run\n",
        },
        "runs",
    ),
    ("empty folder", {"runs/readme.txt": b"x\n"}, "runs"),
    ("missing file", {}, "nope.jsonl"),
]

# Modification times (seconds) by file name; the rest get BASE.
BASE = 1_700_000_000
MTIMES = {"runs/old.jsonl": BASE + 10, "runs/new.jsonl": BASE + 20, "runs/notes.txt": BASE + 30}


def run_case(files: dict, arg: str) -> dict:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        for name, data in files.items():
            p = root / name
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_bytes(data)
            t = MTIMES.get(name, BASE)
            os.utime(p, (t, t))
        out, err = io.StringIO(), io.StringIO()
        cwd = os.getcwd()
        os.chdir(root)
        try:
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                code = cmd_replay(argparse.Namespace(run=arg))
        finally:
            os.chdir(cwd)
    return {"stdout": out.getvalue(), "stderr": err.getvalue(), "code": code}


def main() -> None:
    cases = []
    for name, files, arg in CASES:
        res = run_case(files, arg)
        cases.append(
            {
                "name": name,
                "files": [{"name": n, "hex": d.hex(), "mtime": MTIMES.get(n, BASE)} for n, d in files.items()],
                "arg": arg,
                **res,
            }
        )
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(cases, indent=1, ensure_ascii=False) + "\n")
    print(f"wrote {OUT}", file=sys.stderr)


if __name__ == "__main__":
    main()
