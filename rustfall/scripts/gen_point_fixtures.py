"""Write the Python pointer lane's wire format, gestures and URL rules as
fixtures for Rustfall's parity tests (crates/rustfall-point/tests/).

Run from the repo root after changing src/freefall/point/:

    PYTHONPATH=src python3 rustfall/scripts/gen_point_fixtures.py
"""

import dataclasses
import json
import random
from pathlib import Path

import msgpack

from freefall.config import Config
from freefall.point import PointerError, guard_for, pointer_url
from freefall.point import wire
from freefall.point.dexter import _Steps, check_url, cleartext_remote
from freefall.point.gestures import Gesture, Lane, classify, presses_twice
from freefall.point.wire import Rect, WireError

OUT = Path(__file__).resolve().parent.parent / "crates" / "rustfall-point" / "tests" / "fixtures"


def pack(kind, **fields):
    return msgpack.packb({"type": kind, **fields}, use_bin_type=True)


def raw(obj):
    return msgpack.packb(obj, use_bin_type=True)


# --------------------------------------------------------------- encode
def encodes():
    return [
        {"name": "config", "hex": wire.config("freefall-0.2.0").hex()},
        {"name": "view", "hex": wire.view(Rect(0, 0, 1280, 800), Rect(-3, 40, 300, 70000)).hex()},
        {"name": "warmup", "hex": wire.warmup(b"\xff\xd8" + bytes(range(256)) * 2).hex()},
        {"name": "session_begin", "hex": wire.session("session_begin", "ff_0123456789abcdef0123").hex()},
        {"name": "session_end", "hex": wire.session("session_end", "s-1").hex()},
        {"name": "instruction", "hex": wire.instruction("s1", 'Click the "Search" button é', 0).hex()},
        {"name": "instruction_long", "hex": wire.instruction("s1", "x" * 300, 70000).hex()},
        {
            "name": "obs",
            "hex": wire.obs("s1", b"\x01" * 40, (0.5, 0.25, 1.0, 0.0, -1.5), 3, 0.1, True).hex(),
        },
        {
            "name": "obs_big",
            "hex": wire.obs("s1", b"\x02" * 300, (1e-9, 1.0, 0.0, 0.0, 0.0), 2**40, 12345.678, False).hex(),
        },
        {"name": "keepalive", "hex": wire.keepalive().hex()},
    ]


# --------------------------------------------------------------- decode
SERVER_CONFIG = dict(
    protocol_version=106,
    control_hz=30,
    image_schedule=dict(request_stride=4, images_per_request=1, image_stride=1, image_on_every_capture=True),
    play=dict(button_threshold=0.5, cursor_deadzone=0.0, scroll_threshold=0.5, scroll_gain=1.0),
    combine=dict(name="play_steps", numbers={}),
    model="dexter-1-0.8b",
    allowed_features=[],
)
ROWS = [[0.5, 0.5, 0.0, 0.0, 0.0]] * 4
GOOD = dict(session_id="s1", rows=ROWS, first_frame_id=3, read_frame_id=1, inference_ms=9.0)


def with_(base, **changes):
    out = dict(base)
    for k, v in changes.items():
        if v is DROP:
            out.pop(k, None)
        else:
            out[k] = v
    return out


DROP = object()


def sub(section, **changes):
    return with_(SERVER_CONFIG, **{section: with_(SERVER_CONFIG[section], **changes)})


def decode_inputs():
    out = []
    add = out.append
    # server_config
    add(pack("server_config", **SERVER_CONFIG))
    for pv in (105, 106.0, "106", True, None, [106], 2**64 - 1, -1):
        add(pack("server_config", **with_(SERVER_CONFIG, protocol_version=pv)))
    add(pack("server_config", **with_(SERVER_CONFIG, protocol_version=DROP)))
    add(pack("server_config", **with_(SERVER_CONFIG, model=DROP)))
    add(pack("server_config", **with_(SERVER_CONFIG, model=7)))
    for hz in (0, 1, 240, 241, 30.0, True, "30"):
        add(pack("server_config", **with_(SERVER_CONFIG, control_hz=hz)))
    for k in ("image_schedule", "play", "combine"):
        add(pack("server_config", **with_(SERVER_CONFIG, **{k: DROP})))
        add(pack("server_config", **with_(SERVER_CONFIG, **{k: [1]})))
    add(pack("server_config", **sub("image_schedule", request_stride=1001)))
    add(pack("server_config", **sub("image_schedule", image_stride=DROP)))
    add(pack("server_config", **sub("image_schedule", image_on_every_capture=1)))
    add(pack("server_config", **sub("image_schedule", image_on_every_capture=False)))
    add(pack("server_config", **sub("play", button_threshold=float("nan"))))
    add(pack("server_config", **sub("play", scroll_gain=float("inf"))))
    add(pack("server_config", **sub("play", cursor_deadzone=True)))
    add(pack("server_config", **sub("play", scroll_threshold=2)))
    add(pack("server_config", **sub("play", scroll_threshold="0.5")))
    add(pack("server_config", **sub("combine", name=DROP)))
    add(pack("server_config", **sub("combine", name="mean")))
    add(
        msgpack.packb(
            {**SERVER_CONFIG, "type": "server_config", "play": {**SERVER_CONFIG["play"]}}, use_single_float=True
        )
    )
    # view_set / view_refused
    add(pack("view_set", capture=dict(x=0, y=0, w=300, h=200)))
    add(pack("view_set", capture=dict(x=-5, y=2**20, w=1, h=1)))
    add(pack("view_set", capture=dict(x=0, y=0, w=0, h=10)))
    add(pack("view_set", capture=dict(x=0, y=0, w=10, h=-1)))
    add(pack("view_set", capture=dict(x=0, y=0, w=2**20 + 1, h=10)))
    add(pack("view_set", capture=dict(x=0.0, y=0, w=10, h=10)))
    add(pack("view_set", capture=dict(x=0, y=0, w=10)))
    add(pack("view_set", capture=[0, 0, 10, 10]))
    add(pack("view_set"))
    add(pack("view_refused", reason="too big"))
    add(pack("view_refused", reason="é" * 400))
    add(pack("view_refused", reason=b"bytes"))
    add(pack("view_refused"))
    # simple ones
    for kind in ("warmup_done", "keepalive"):
        add(pack(kind))
        add(pack(kind, extra=[1, 2]))
    for kind in ("session_ready", "session_ended"):
        for sid in ("s1", "a" * 64, "a" * 65, "", "../x", "s 1", "é", 5):
            add(pack(kind, session_id=sid))
        add(pack(kind))
    add(pack("obs_ack", session_id="s1", frame_id=7))
    add(pack("obs_ack", session_id="s1", frame_id=2**53))
    add(pack("obs_ack", session_id="s1", frame_id=2**53 + 1))
    add(pack("obs_ack", session_id="s1", frame_id=-(2**53) - 1))
    add(pack("obs_ack", session_id="s1", frame_id=False))
    add(pack("obs_ack", session_id="s1"))
    add(pack("obs_ack", frame_id=1))
    # actions
    add(pack("actions", **GOOD))
    add(pack("actions", **with_(GOOD, rows=[[0, 1, 1, 0, -2]])))
    add(pack("actions", **with_(GOOD, rows=[[0.5, 0.5, 0, 0, 0]] * 64)))
    add(pack("actions", **with_(GOOD, rows=[[0.5, 0.5, 0, 0, 0]] * 65)))
    add(pack("actions", **with_(GOOD, rows=[])))
    add(pack("actions", **with_(GOOD, rows=[[0.5, 0.5, 0, 0]])))
    add(pack("actions", **with_(GOOD, rows=[[0.5, 0.5, 0, 0, 0, 0]])))
    add(pack("actions", **with_(GOOD, rows=[(0.5, 0.5, 0, 0, 0)])))
    add(pack("actions", **with_(GOOD, rows=[[float("nan"), 0.5, 0, 0, 0]])))
    add(pack("actions", **with_(GOOD, rows=[[True, 0.5, 0, 0, 0]])))
    add(pack("actions", **with_(GOOD, rows=[["0.5", 0.5, 0, 0, 0]])))
    add(pack("actions", **with_(GOOD, rows=[[None, 0.5, 0, 0, 0]])))
    add(pack("actions", **with_(GOOD, rows=[[2**64 - 1, 0.5, 0, 0, 0]])))
    add(pack("actions", **with_(GOOD, rows="rows")))
    add(pack("actions", **with_(GOOD, rows=[5])))
    add(pack("actions", **with_(GOOD, first_frame_id=1)))
    add(pack("actions", **with_(GOOD, first_frame_id=0)))
    add(pack("actions", **with_(GOOD, first_frame_id=DROP)))
    add(pack("actions", **with_(GOOD, read_frame_id=1.0)))
    add(pack("actions", **with_(GOOD, inference_ms=12)))
    add(pack("actions", **with_(GOOD, inference_ms=float("-inf"))))
    add(pack("actions", **with_(GOOD, inference_ms=DROP)))
    for status in ("none", "complete", "impossible", None, "maybe", "", 3, ["complete"], {"complete": True}, True):
        add(pack("actions", **with_(GOOD, step_status=status)))
    add(pack("actions", **with_(GOOD, session_id="../x")))
    add(pack("actions", **with_(GOOD, session_id=DROP)))
    add(pack("actions", **with_(GOOD, session_id="../x", rows=[])))
    # malformed
    add(b"\xc1not msgpack")
    add(b"")
    add(pack("keepalive") + b"\x00")
    add(raw([1, 2]))
    add(raw("keepalive"))
    add(raw({"kind": "keepalive"}))
    add(raw({"type": 5}))
    add(raw({b"type": "keepalive"}))
    add(raw({"type": b"keepalive"}))
    add(b"\x81\x01\xa9keepalive")  # int key
    add(b"\x81\xa4type\xa2\xff\xfe")  # invalid UTF-8
    add(b"\x82\xa4type\xa4ping\xa4type\xa9keepalive")  # duplicate key: the last wins
    add(b"\x82\xa4type\xa9keepalive\xa4type\xa4ping")
    add(pack("shell", cmd="rm"))
    add(pack("Keepalive"))
    add(pack("actions", **{**GOOD, "step_status": msgpack.ExtType(5, b"x")}))
    return out


def jsonable(value):
    if dataclasses.is_dataclass(value):
        return {k: jsonable(v) for k, v in dataclasses.asdict(value).items()}
    if isinstance(value, (tuple, list)):
        return [jsonable(v) for v in value]
    if isinstance(value, dict):
        return {k: jsonable(v) for k, v in value.items()}
    return value


def decodes():
    cases = []
    for data in decode_inputs():
        try:
            kind, value = wire.decode(data)
            cases.append({"hex": data.hex(), "kind": kind, "value": jsonable(value)})
        except WireError as exc:
            cases.append({"hex": data.hex(), "error": str(exc)})
    return cases


# --------------------------------------------------------------- gestures
def random_rows(rng):
    n = rng.choice([1, 2, 3, 4, 4, 4, 6])
    x, y = rng.choice([0.0, 1.0, 0.5, rng.random(), -0.2, 1.3]), rng.random()
    levels = [0.0, 0.0, 0.0, 1.0, 0.5, 0.49, 0.51, 0.9]
    scroll = [0.0, 0.0, 0.0, 0.0, 1.0, -1.0, 0.3, -0.6, 2.5, -2.5, 0.5]
    return [[x, y, rng.choice(levels), rng.choice(levels[:4]), rng.choice(scroll)] for _ in range(n)]


def classifies(rng):
    cases = []
    for _ in range(600):
        rows = random_rows(rng)
        held = rng.random() < 0.3
        th = rng.choice([(0.5, 0.5, 1.0), (0.5, 0.5, 1.7), (0.3, 0.25, 0.4), (0.5, 0.5, -1.0)])
        g = classify(rows, held, *th)
        cases.append(
            {
                "rows": rows,
                "held": held,
                "thresholds": list(th),
                "gesture": {"kind": g.kind, "x": g.x, "y": g.y, "ticks": g.ticks},
                "presses_twice": presses_twice(rows),
            }
        )
    return cases


KINDS = ["move", "move", "hold", "hold", "release", "click", "double", "right", "scroll"]


def lanes(rng):
    cases = []
    for _ in range(80):
        cap = Rect(rng.randint(0, 200), rng.randint(0, 200), rng.randint(1, 900), rng.randint(1, 700))
        start = rng.choice([None, (cap.x + cap.w // 2, cap.y + cap.h // 2)])
        lane = Lane(cap, cursor=start)
        steps = []
        for _ in range(rng.randint(1, 25)):
            kind = rng.choice(KINDS)
            x = rng.choice([rng.random(), 0.0, 1.0, 0.5, 0.501, 0.0025, -0.5, 1.5])
            y = rng.choice([rng.random(), 0.5, 1.0, 0.5 + 1 / (2 * cap.h)])
            ticks = rng.choice([1, -1, 2, -3]) if kind == "scroll" else 0
            lines = lane.lines(Gesture(kind, x, y, ticks))
            steps.append({"kind": kind, "x": x, "y": y, "ticks": ticks, "lines": lines})
        cases.append({"capture": dataclasses.asdict(cap), "cursor": start, "steps": steps, "sent": lane.sent})
    return cases


def pacing(rng):
    cases = []
    for _ in range(40):
        stride = rng.randint(1, 6)
        s = _Steps(stride)
        ops = []
        frame = 0
        for _ in range(30):
            frame += rng.randint(0, 3)
            op = rng.choice(["due", "due", "requested", "take"])
            if op == "due":
                ops.append({"op": "due", "frame": frame, "out": s.due(frame)})
            elif op == "requested":
                s.requested(frame)
                ops.append({"op": "requested", "frame": frame})
            else:
                n = rng.randint(1, 6)
                rows = [[0.5, 0.5, rng.choice([0.0, 1.0]), 0.0, 0.0] for _ in range(n)]
                read = rng.randint(0, 50)
                first = read + rng.randint(1, 8)
                actions = wire.Actions("s1", tuple(tuple(r) for r in rows), first, read, 1.0, None)
                s.take(actions, frame)
                ops.append({"op": "take", "frame": frame, "rows": rows, "first": first, "read": read})
            ops[-1]["state"] = {
                "last_request": s.last_request,
                "awaiting": s.awaiting,
                "request_after": s.request_after,
                "steps_end": s.steps_end,
                "rows": len(s.rows),
                "last_row": [s.rows[-1][0], list(s.rows[-1][1])] if s.rows else None,
            }
        cases.append({"stride": stride, "ops": ops})
    return cases


# --------------------------------------------------------------- URLs
AT = chr(64)
URLS = [
    "ws://127.0.0.1:8770/ws",
    "wss://gpu.example:443/ws",
    "WS://Localhost:8770/ws",
    "ws://localhost/ws",
    "ws://[::1]:8770/ws",
    "ws://[::1/ws",
    "ws://[nothost]:8770/ws",
    "ws://[v1.x]:8770/ws",
    "ws://127.0.0.2:8770/ws",
    "ws://10.0.0.5:8765/ws",
    "ws://gpu.local:8765/ws",
    "ws://0.0.0.0:8765/ws",
    "ws://:8765/ws",
    "ws:///ws",
    "ws://host:8765",
    "ws://host:8765/",
    "ws://host:8765/ws/",
    "ws://host:8765/other",
    "ws://host:8765/ws?a=1",
    "ws://host:8765/ws?",
    "ws://host:8765/ws#frag",
    "ws://host:8765/ws#",
    "  ws://host:8765/ws",
    "ws://ho\tst:8765/ws",
    "http://x/ws",
    "https://x/ws",
    "x/ws",
    "/ws",
    "",
    "ftp://h" + AT + "example.com",
    "http://user:hunter2" + AT + "example.com/ws",
    "wss://user:hunter2" + AT + "example.com/ws",
    "user:hunter2" + AT + "example.com/ws",
    "ws://hunter2" + AT + "example.com:99999/ws",
    "ws://host/ws" + AT + "x",
    "ws://host:8765/w" + AT + "s",
    "1ws://host/ws",
    "w+s://host/ws",
]


def urls():
    cases = []
    for url in URLS:
        try:
            ok = check_url(url)
            case = {"url": url, "ok": ok}
        except PointerError as exc:
            case = {"url": url, "error": str(exc)}
        try:
            case["cleartext_remote"] = cleartext_remote(url)
        except ValueError:
            case["cleartext_remote"] = None
        cases.append(case)
    return cases


SPECS = [
    ("dexter", "ws://127.0.0.1:8770/ws", False),
    ("dexter", "", False),
    ("Dexter : ws://127.0.0.1:1/ws", "", False),
    ("dexter:wss://gpu.example:443/ws", "", False),
    ("dexter:ws://10.0.0.5:8765/ws", "", False),
    ("dexter:ws://10.0.0.5:8765/ws", "", True),
    ("dexter:ws://gpu.example:8765/ws", "", False),
    ("dexter:http://x/ws", "", False),
    ("dexter:ws://x/other", "ws://127.0.0.1:8770/ws", False),
    ("dexter", "ws://x/ws?a=1", True),
    ("other", "ws://127.0.0.1:8770/ws", False),
    ("other:thing", "", False),
    ("", "", False),
]


def pointer_urls():
    cases = []
    for spec, url, clear in SPECS:
        cfg = Config(dexter_url=url, dexter_allow_cleartext=clear)
        try:
            cases.append({"spec": spec, "dexter_url": url, "allow": clear, "ok": pointer_url(spec, cfg)})
        except PointerError as exc:
            cases.append({"spec": spec, "dexter_url": url, "allow": clear, "error": str(exc)})
    return cases


def guards():
    cases = []
    for box in ("", "1,2,3,4", " 1, 2 ,3,4", "1,2,3", "a,b,c,d", "1,2,3,4,5", "-1,0,+3,4", "1.0,2,3,4"):
        try:
            g = guard_for(Config(pointer_guard_box=box))
            cases.append({"box": box, "ok": g is not None})
        except PointerError as exc:
            cases.append({"box": box, "error": str(exc)})
    return cases


def main():
    rng = random.Random(106)
    OUT.mkdir(parents=True, exist_ok=True)
    data = {
        "encode": encodes(),
        "decode": decodes(),
        "classify": classifies(rng),
        "lanes": lanes(rng),
        "pacing": pacing(rng),
        "urls": urls(),
        "pointer_urls": pointer_urls(),
        "guards": guards(),
    }
    path = OUT / "point.json"
    path.write_text(json.dumps(data, indent=1, ensure_ascii=False) + "\n")
    print(f"wrote {path.relative_to(Path.cwd()) if path.is_relative_to(Path.cwd()) else path}")


if __name__ == "__main__":
    main()
