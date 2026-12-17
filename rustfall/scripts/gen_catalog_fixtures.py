"""Write the model catalog parity fixtures for Rustfall
(crates/rustfall-llm/tests/fixtures/catalog.json): how the Python brain
parses OpenRouter and Vercel model lists, which cached copies it trusts,
whole `catalog.load` runs (cache, network, stale cache) and what
`freefall models` prints, as text and as --json.

Run from the repo root after changing src/freefall/catalog.py or cmd_models:

    PYTHONPATH=src python3 rustfall/scripts/gen_catalog_fixtures.py
"""

import contextlib
import io
import json
import tempfile
from pathlib import Path

import httpx

from freefall import catalog, cli
from freefall.config import Config

OUT = Path(__file__).resolve().parent.parent / "crates" / "rustfall-llm" / "tests" / "fixtures" / "catalog.json"

OR_ROWS = [
    {
        "id": "google/gemini-3.1-flash-lite",
        "name": "Gemini 3.1 Flash Lite",
        "context_length": 1000000,
        "architecture": {"input_modalities": ["text", "image"], "output_modalities": ["text"]},
        "supported_parameters": ["tools", "max_tokens"],
    },
    {
        "id": "text/only",
        "name": "Text only",
        "architecture": {"input_modalities": ["text"], "output_modalities": ["text"]},
        "supported_parameters": ["tools"],
    },
    {
        "id": "vision/no-tools",
        "architecture": {"input_modalities": ["image", "text"], "output_modalities": ["text"]},
        "supported_parameters": ["max_tokens"],
    },
    {"id": "image/maker", "architecture": {"output_modalities": ["image"]}, "supported_parameters": ["tools"]},
    {"id": "a/strings", "architecture": {"input_modalities": "text+image", "output_modalities": "text"}},
    {"id": "b/context-text", "context_length": "131072", "architecture": None},
    {"id": "b/context-float", "context_length": 8192.9, "name": ""},
    {"id": "b/context-bad", "context_length": "lots"},
    {"id": "b/context-bool", "context_length": True},
    {"id": "b/context-list", "context_length": [1]},
    {"id": 42, "name": 7},
    {"id": ""},
    {"name": "no id"},
    "not an object",
    {"id": "z/unicode", "name": "Modèle ✓ 中文", "supported_parameters": ["tools"]},
    {"id": "c/dup", "name": "first"},
    {"id": "c/dup", "name": "second"},
]
VERCEL_ROWS = [
    {
        "id": "openai/gpt-6-luna",
        "name": "GPT-6 Luna",
        "type": "language",
        "context_window": 400000,
        "tags": ["vision", "tool-use", "reasoning"],
        "modalities": {"input": ["text", "image"], "output": ["text"]},
    },
    {"id": "alibaba/qwen-3-14b", "type": "language", "tags": ["tool-use"], "modalities": {"input": ["text"]}},
    {"id": "alibaba/happywan", "type": "video", "tags": ["vision"]},
    {"id": "xai/grok-vision", "type": "language", "tags": ["vision"], "supported_parameters": ["tools"]},
    {"id": "no/type", "modalities": {"output": ["image"]}},
    {"id": "no/type-text", "modalities": None, "tags": None, "context_window": "2048"},
]
BODIES = [
    ("openrouter", {"data": OR_ROWS}),
    ("vercel", {"object": "list", "data": VERCEL_ROWS}),
    ("openrouter", {"data": []}),
    ("openrouter", {"models": []}),
    ("vercel", ["not", "an", "object"]),
    ("vercel", {"data": {"id": "x"}}),
]

GOOD = {"id": "saved", "name": "Saved", "vision": True, "tools": True, "context": 4096}
CACHES = [
    json.dumps({"fetched_at": 100, "models": [GOOD]}),
    json.dumps({"fetched_at": 100.5, "models": []}),
    json.dumps({"fetched_at": "100", "models": [GOOD]}),
    json.dumps({"fetched_at": True, "models": [GOOD]}),
    json.dumps({"fetched_at": "soon", "models": [GOOD]}),
    json.dumps({"models": [GOOD]}),
    json.dumps({"fetched_at": 100, "models": {}}),
    json.dumps({"fetched_at": 100, "models": [GOOD, {**GOOD, "id": ["bad"]}]}),
    json.dumps({"fetched_at": 100, "models": [{**GOOD, "id": "  "}]}),
    json.dumps({"fetched_at": 100, "models": [{**GOOD, "name": None}]}),
    json.dumps({"fetched_at": 100, "models": [{**GOOD, "vision": "false"}]}),
    json.dumps({"fetched_at": 100, "models": [{**GOOD, "context": True}]}),
    json.dumps({"fetched_at": 100, "models": [{**GOOD, "context": -1}]}),
    json.dumps({"fetched_at": 100, "models": [{**GOOD, "context": 5.0}]}),
    json.dumps({"fetched_at": 100, "models": [{**GOOD, "extra": 1}]}),
    "not json",
    "[]",
]

TTL = catalog.TTL_S
NET = {"status": 200, "body": json.dumps({"data": [{"id": "fresh", "supported_parameters": ["tools"]}]})}
CACHED = json.dumps({"fetched_at": 1000, "models": [GOOD]})
# (name, vendor, cached file or None, [(now, refresh, reply)]) where reply is
# {"status", "body"} or "refused" (nothing listens).
RUNS = [
    ("fresh fetch, then the cache", "openrouter", None, [(5000, False, NET), (5001, False, None)]),
    ("cache under a day old", "openrouter", CACHED, [(1000 + TTL - 1, False, None)]),
    ("cache a day old is fetched again", "vercel", CACHED, [(1000 + TTL, False, NET)]),
    ("cache from the future is fetched again", "openrouter", CACHED, [(999, False, NET)]),
    ("refresh skips the cache", "openrouter", CACHED, [(1001, True, NET)]),
    ("HTTP error, stale cache", "openrouter", CACHED, [(1000 + TTL, False, {"status": 503, "body": "busy"})]),
    ("not JSON, stale cache", "openrouter", CACHED, [(1000 + TTL, True, {"status": 200, "body": "<html>"})]),
    ("no list, stale cache", "vercel", CACHED, [(1000 + TTL, True, {"status": 200, "body": "{}"})]),
    ("refused, stale cache", "openrouter", CACHED, [(1000 + TTL, True, "refused")]),
    ("HTTP error, no cache", "openrouter", None, [(5000, False, {"status": 404, "body": ""})]),
    ("refused, no cache", "vercel", None, [(5000, False, "refused")]),
    ("redirect is not followed", "openrouter", None, [(5000, False, {"status": 302, "body": ""})]),
    (
        "bad cache is fetched again",
        "openrouter",
        json.dumps({"fetched_at": 1000, "models": [{"id": 1}]}),
        [(1001, False, NET)],
    ),
]
TESTED = {"models": {"openrouter": ["fresh", "saved", 5], "vercel": "fresh"}}


def model_rows(models):
    return [
        {"id": m.id, "name": m.name, "vision": m.vision, "tools": m.tools, "context": m.context, "tested": m.tested}
        for m in models
    ]


def parse_cases():
    out = []
    for vendor, body in BODIES:
        try:
            out.append({"vendor": vendor, "body": body, "models": model_rows(catalog.parse(vendor, body))})
        except catalog.CatalogError as exc:
            out.append({"vendor": vendor, "body": body, "error": str(exc)})
    return out


def cache_cases():
    out = []
    with tempfile.TemporaryDirectory() as d:
        path = Path(d) / "c.json"
        for text in CACHES:
            path.write_text(text, encoding="utf-8")
            got = catalog._read_cache(path)
            out.append(
                {"file": text, "read": None if got is None else {"fetched_at": got[0], "models": model_rows(got[1])}}
            )
    return out


class Refused(httpx.BaseTransport):
    def handle_request(self, request):
        raise httpx.ConnectError("refused", request=request)


def run_cases():
    out = []
    for name, vendor, cached, steps in RUNS:
        with tempfile.TemporaryDirectory() as d:
            cfg = Config(data_dir=d)
            tested = Path(d) / "tested.json"
            tested.write_text(json.dumps(TESTED), encoding="utf-8")
            path = catalog.cache_path(cfg, vendor)
            if cached is not None:
                path.parent.mkdir(parents=True)
                path.write_text(cached, encoding="utf-8")
            results = []
            for now, refresh, reply in steps:
                if reply == "refused":
                    transport = Refused()
                elif reply is None:
                    transport = httpx.MockTransport(lambda _: (_ for _ in ()).throw(AssertionError("fetched")))
                else:
                    transport = httpx.MockTransport(
                        lambda _, r=reply: httpx.Response(r["status"], content=r["body"].encode())
                    )
                try:
                    cat = catalog.load(
                        vendor, cfg, refresh=refresh, now=lambda n=now: n, transport=transport, tested_path=tested
                    )
                    result = {
                        "source": cat.source,
                        "fetched_at": cat.fetched_at,
                        "date": cat.date,
                        "models": model_rows(cat.models),
                    }
                except catalog.CatalogError as exc:
                    result = {"error": str(exc)}
                saved = json.loads(path.read_text(encoding="utf-8")) if path.exists() else None
                results.append({"now": now, "refresh": refresh, "reply": reply, "result": result, "cache": saved})
            out.append({"name": name, "vendor": vendor, "cached": cached, "steps": results})
    return out


OUTPUT_MODELS = [
    catalog.Model("google/gemini-3.1-flash-lite", "Gemini 3.1 Flash Lite", True, True, 1000000, True),
    catalog.Model("text/only", "Text only", False, True, 0),
    catalog.Model("vision/no-tools", "vision/no-tools", True, False, 0),
    catalog.Model("x/none", "Modèle ✓", False, False, 12),
]
OUTPUT_AT = 1765000000.25
OUTPUT_SOURCE = "stale cache (network failed: ConnectError)"


def output_cases():
    """What `freefall models` prints for one catalog, per flag set."""
    models = OUTPUT_MODELS
    out = []
    for vision, tools, as_json in (
        (False, False, False),
        (True, False, False),
        (True, True, False),
        (False, True, True),
        (True, True, True),
    ):
        cat = catalog.Catalog("openrouter", [catalog.Model(**vars(m)) for m in models], OUTPUT_AT, OUTPUT_SOURCE)
        saved = catalog.load
        catalog.load = lambda *a, c=cat, **k: c
        buf = io.StringIO()
        try:
            with contextlib.redirect_stdout(buf):
                args = (
                    ["models", "--provider", "openrouter"]
                    + ["--vision"] * vision
                    + ["--tools"] * tools
                    + ["--json"] * as_json
                )
                code = cli.main(args)
        finally:
            catalog.load = saved
        out.append({"vision": vision, "tools": tools, "json": as_json, "code": code, "stdout": buf.getvalue()})
    return out


def date_cases():
    return [
        {"fetched_at": t, "date": catalog.Catalog("x", [], t, "").date}
        for t in (0, 1765000000.25, 951782400, 4102444799.999, 1709164800)
    ]


def main() -> None:
    data = {
        "ttl_s": TTL,
        "user_agent": catalog.USER_AGENT,
        "parse": parse_cases(),
        "cache": cache_cases(),
        "tested": TESTED,
        "runs": run_cases(),
        "output_catalog": {"fetched_at": OUTPUT_AT, "source": OUTPUT_SOURCE, "models": model_rows(OUTPUT_MODELS)},
        "output": output_cases(),
        "dates": date_cases(),
    }
    OUT.write_text(json.dumps(data, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
