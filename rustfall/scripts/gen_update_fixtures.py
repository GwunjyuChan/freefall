"""Write built-in update parity fixtures for Rustfall (crates/rustfall-update/).

tests/fixtures/update.json holds what the Python updater decides: versions,
platform ids, allowed URLs, the loopback test feed, key files, signatures,
the strict manifest schema, the release it picks, and whole `check` and
`download` runs against the fake GitHub of tests/fake_github.py. Each run
stores its feed (releases.json and every file), the redirects, the result
and the paths requested, so the Rust tests serve the same feed on 127.0.0.1.

The keys are fixed test keys (Ed25519 is deterministic), so the fixture does
not change between runs; only their public halves are written.

Run from the repo root after changing src/freefall/update.py:

    PYTHONPATH=src python3 rustfall/scripts/gen_update_fixtures.py
"""

import base64
import hashlib
import json
import sys
import tempfile
from pathlib import Path

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

from freefall import update
from freefall.update import Feed, UpdateError

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tests"))

from fake_github import FakeGitHub, keys_json, manifest_for, write_release  # noqa: E402

OUT = Path(__file__).resolve().parent.parent / "crates" / "rustfall-update" / "tests" / "fixtures" / "update.json"
DMG = b"fake dmg bytes " * 100
MSI = b"fake msi bytes " * 50


def test_key(n: int) -> tuple[bytes, bytes]:
    """A fixed test key pair (private raw, public raw)."""
    k = Ed25519PrivateKey.from_private_bytes(bytes((n + i) % 256 for i in range(32)))
    raw = serialization.Encoding.Raw
    return (
        k.private_bytes(raw, serialization.PrivateFormat.Raw, serialization.NoEncryption()),
        k.public_key().public_bytes(raw, serialization.PublicFormat.Raw),
    )


PRIV, PUB = test_key(1)
PRIV2, PUB2 = test_key(2)


def b64(b: bytes) -> str:
    return base64.b64encode(b).decode()


def outcome(fn, *args):
    try:
        return {"ok": fn(*args)}
    except UpdateError as exc:
        return {"error": str(exc)}


def manifest(**changes) -> bytes:
    m = manifest_for("0.3.0", {"macos-arm64": DMG})
    m.update(changes)
    return json.dumps(m).encode()


def asset(**kw):
    a = {"name": "a.dmg", "sha256": "0" * 64, "size": 1, "team_id": None}
    a.update(kw)
    return {"macos-arm64": a}


MANIFESTS = [
    manifest(),
    (json.dumps(manifest_for("0.3.0", {"macos-arm64": DMG, "windows-x64": MSI}, team_id="ABCDE12345")) + "\n").encode(),
    manifest(schema=2),
    manifest(schema=1.0),
    manifest(schema=True),
    manifest(schema="1"),
    manifest(version="0.3"),
    manifest(version=3),
    manifest(version="0.03.0"),
    manifest(tag="v0.3.1"),
    manifest(extra=1),
    manifest(published=None),
    manifest(notes_url=5),
    manifest(assets=[]),
    manifest(assets={}),
    manifest(assets=asset(name="../x.dmg")),
    manifest(assets=asset(name="a..dmg")),
    manifest(assets=asset(name=".a.dmg")),
    manifest(assets=asset(name="a" * 129)),
    manifest(assets=asset(name=7)),
    manifest(assets=asset(url="x")),
    manifest(assets=asset(size=0)),
    manifest(assets=asset(size=1.0)),
    manifest(assets=asset(size=True)),
    manifest(assets=asset(size=2 * 1024**3 + 1)),
    manifest(assets=asset(sha256="A" * 64)),
    manifest(assets=asset(sha256="0" * 63)),
    manifest(assets=asset(team_id="bad")),
    manifest(assets=asset(team_id="")),
    manifest(assets=asset(team_id=5)),
    manifest(assets={"windows-x64": {"name": "a.msi", "sha256": "0" * 64, "size": 1, "publisher": "x" * 201}}),
    manifest(assets={"windows-x64": {"name": "a.msi", "sha256": "0" * 64, "size": 1, "publisher": "Example Ltd"}}),
    manifest(assets={"linux-x86_64": {"name": "a.AppImage", "sha256": "0" * 64, "size": 3}}),
    manifest(assets={"plan9": {"name": "a", "sha256": "0" * 64, "size": 1}}),
    manifest(assets={"macos-arm64": "a.dmg"}),
    b"not json",
    b"[1, 2]",
    b"\xff\xfe",
]


def parsed(m):
    return {
        "version": m.version,
        "tag": m.tag,
        "published": m.published,
        "notes_url": m.notes_url,
        "assets": [vars(a) for a in m.assets.values()],
    }


SIGNED = manifest()
SIG = base64.b64encode(Ed25519PrivateKey.from_private_bytes(PRIV).sign(SIGNED)) + b"\n"


def signatures():
    cases = [
        (SIGNED, SIG, [PUB]),
        (SIGNED, SIG, [PUB2, PUB]),
        (SIGNED, SIG, [PUB2]),
        (SIGNED + b" ", SIG, [PUB]),
        (SIGNED, b"bm90IGEgc2lnbmF0dXJl\n", [PUB]),
        (SIGNED, b"!!!", [PUB]),
        (SIGNED, b" " + SIG[:40] + b"\n " + SIG[40:], [PUB]),
        (SIGNED, SIG, []),
    ]
    out = []
    for m, s, keys in cases:
        r = outcome(update.verify_signature, m, s, keys)
        out.append({"manifest": b64(m), "sig": b64(s), "keys": [b64(k) for k in keys], **r})
    return out


def key_files():
    texts = [
        keys_json(PUB),
        keys_json(PUB, PUB2),
        json.dumps({"schema": 1, "keys": []}),
        json.dumps({"schema": 1, "keys": [{"id": "x", "ed25519": "AAAA"}]}),
        json.dumps({"schema": 1, "keys": [{"id": "x"}]}),
        json.dumps({"schema": 1, "keys": [{"id": "x", "ed25519": "not base64!"}]}),
        json.dumps({"schema": 1}),
        json.dumps([1]),
        "{",
    ]
    out = []
    with tempfile.TemporaryDirectory() as d:
        p = Path(d) / "keys.json"
        for t in texts:
            p.write_text(t)
            r = outcome(lambda: [b64(k) for k in update.load_keys(p)])
            out.append({"text": t, **r})
    return out


def releases_cases():
    def rel(tag, draft=False, prerelease=False, names=(update.MANIFEST_NAME, update.SIGNATURE_NAME)):
        return {"tag_name": tag, "draft": draft, "prerelease": prerelease, "assets": [{"name": n} for n in names]}

    lists = [
        [rel("v0.3.0"), rel("v0.10.0"), rel("v0.4.1")],
        [rel("v0.9.0", draft=True), rel("v0.8.0", prerelease=True), rel("v0.7.0", draft=None)],
        [rel("v9.0.0-beta"), rel("v8.0.0", names=()), rel("v7.0.0", names=(update.MANIFEST_NAME,)), rel("v0.2.1")],
        [rel("v0.2.0"), rel("v0.1.9"), rel("0.5.0"), {"tag_name": 5}, "junk"],
        {"not": "a list"},
        [],
    ]
    return [
        {"releases": rs, "current": [0, 2, 0], "tag": (update.pick_release(rs, (0, 2, 0)) or {}).get("tag_name")}
        for rs in lists
    ]


# ------------------------------------------------------------- whole runs
def feed_files(root: Path) -> dict:
    return {
        str(p.relative_to(root)).replace("\\", "/"): b64(p.read_bytes()) for p in sorted(root.rglob("*")) if p.is_file()
    }


def scenario(name, cmd, setup, keys=(PUB,), current="0.2.0", platform="macos-arm64", redirects=None):
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        root = tmp / "feed"
        root.mkdir()
        setup(root)
        keys_file = tmp / "keys.json"
        if keys is not None:
            keys_file.write_text(keys_json(*keys))
        dl = tmp / "dl"
        with FakeGitHub(root) as gh:
            for k, v in (redirects or {}).items():
                gh.redirects[k] = v.replace("{BASE}", gh.base)
            f = Feed.loopback(gh.base, keys_file=keys_file)
            if cmd == "check":
                r = outcome(lambda: update.check(current, platform, f))
            else:
                r = outcome(lambda: update.download(current, dl, platform, f))
            text = json.dumps(r).replace(gh.base, "{BASE}").replace(json.dumps(str(dl))[1:-1], "{DIR}")
            r = json.loads(text)
            requests = [path for _, path, _, _ in gh.requests]
            headers = sorted({h.lower() for _, _, hs, _ in gh.requests for h in hs})
        files = sorted(p.name for p in dl.iterdir()) if dl.exists() else None
        return {
            "name": name,
            "cmd": cmd,
            "current": current,
            "platform": platform,
            "keys": None if keys is None else [b64(k) for k in keys],
            "feed": feed_files(root),
            "redirects": redirects or {},
            "requests": requests,
            "headers": headers,
            "files": files,
            **r,
        }


def rel(version, priv=PRIV, files=None, **kw):
    return lambda root: write_release(root, version, files or {"macos-arm64": DMG}, priv, **kw)


def chain(*steps):
    def run(root):
        for s in steps:
            s(root)

    return run


def tamper(root):
    d = rel("0.3.0")(root)
    m = (d / update.MANIFEST_NAME).read_bytes()
    (d / update.MANIFEST_NAME).write_bytes(m.replace(hashlib.sha256(DMG).hexdigest().encode(), b"0" * 64))


def swap_installer(data):
    def run(root):
        d = rel("0.3.0")(root)
        (d / "Freefall-macOS.dmg").write_bytes(data)

    return run


def moved(root):
    d = rel("0.3.0")(root)
    (d / "moved.dmg").write_bytes(DMG)


def scenarios():
    old = (json.dumps(manifest_for("0.1.0", {"macos-arm64": DMG})) + "\n").encode()
    other = (json.dumps(manifest_for("0.4.0", {"macos-arm64": DMG})) + "\n").encode()
    both = {"macos-arm64": DMG, "windows-x64": MSI}
    moved_url = "{BASE}/" + update.FEED_REPO + "/releases/download/v0.3.0/moved.dmg"
    return [
        scenario("newer", "check", chain(rel("0.2.0"), rel("0.3.0", team_id="ABCDE12345"))),
        scenario("draft", "check", rel("0.9.0", draft=True)),
        scenario("prerelease", "check", rel("0.9.0", prerelease=True)),
        scenario("same", "check", rel("0.2.0")),
        scenario("older", "check", rel("0.1.9")),
        scenario("newest_of_several", "check", chain(rel("0.3.0"), rel("0.10.0"), rel("0.4.1"))),
        scenario("downgrade", "check", rel("0.3.0", manifest=old)),
        scenario("other_tag", "check", rel("0.3.0", manifest=other)),
        scenario("no_build", "check", rel("0.3.0"), platform="linux-x86_64"),
        scenario("windows", "check", rel("0.3.0", files=both), platform="windows-x64"),
        scenario("bad_signature", "check", rel("0.3.0", signature=b"bm90IGEgc2lnbmF0dXJl\n")),
        scenario("tampered", "check", tamper),
        scenario("wrong_key", "check", rel("0.3.0"), keys=(PUB2,)),
        scenario("rotated_keys", "check", rel("0.3.0", priv=PRIV2), keys=(PUB, PUB2)),
        scenario("no_key", "check", rel("0.3.0"), keys=()),
        scenario("no_key_file", "check", rel("0.3.0"), keys=None),
        scenario("bad_current", "check", rel("0.3.0"), current="0.2"),
        scenario("unsigned_manifest", "check", rel("0.3.0", priv=None)),
        scenario("download", "download", rel("0.3.0")),
        scenario("download_no_key", "download", rel("0.3.0"), keys=()),
        scenario("download_up_to_date", "download", rel("0.2.0")),
        scenario("sha_mismatch", "download", swap_installer(b"x" * len(DMG))),
        scenario("too_big", "download", swap_installer(DMG + b"!")),
        scenario("short", "download", swap_installer(DMG[:-5])),
        scenario(
            "redirect_foreign",
            "download",
            rel("0.3.0"),
            redirects={"Freefall-macOS.dmg": "http://127.0.0.2:9/evil.dmg"},
        ),
        scenario(
            "redirect_https",
            "download",
            rel("0.3.0"),
            redirects={"Freefall-macOS.dmg": "https://evil.example.com/x.dmg"},
        ),
        scenario("redirect_followed", "download", moved, redirects={"Freefall-macOS.dmg": moved_url}),
        scenario(
            "redirect_loop",
            "download",
            rel("0.3.0"),
            redirects={"Freefall-macOS.dmg": moved_url.replace("moved", "Freefall-macOS")},
        ),
        scenario("redirect_nowhere", "download", rel("0.3.0"), redirects={"Freefall-macOS.dmg": ""}),
        scenario(
            "missing_installer",
            "download",
            chain(rel("0.3.0"), lambda root: (root / "v0.3.0" / "Freefall-macOS.dmg").unlink()),
        ),
    ]


def main():
    real = Feed()
    urls = [
        "http://github.com/x",
        "https://github.com.evil.com/x",
        "https://user:pw" + "@github.com/x",
        "https://evil.com/x",
        "ftp://github.com/x",
        "https://raw.githubusercontent.com/x",
        "https://github.com/a",
        "https://api.github.com/a",
        "https://GitHub.com/a",
        "https://github.com:443/a",
        "https://objects.githubusercontent.com/a",
        "https://release-assets.githubusercontent.com/a",
    ]
    loop = Feed.loopback("http://127.0.0.1:4000", keys_file=None)
    loop_urls = [
        "http://127.0.0.1:4000/a",
        "http://127.0.0.1:4001/a",
        "http://localhost:4000/a",
        "https://127.0.0.1:4000/a",
    ]
    out = {
        "repo": update.FEED_REPO,
        "shipped_keys": len(update.load_keys()),
        "real_feed": {
            "releases_api": real.releases_api,
            "releases_page": real.releases_page,
            "asset_url": real.asset_url("v1.2.3", "Freefall-macOS.dmg"),
        },
        "versions": [
            {"text": t, **outcome(lambda x: list(update.parse_version(x)), t)}
            for t in [
                "1.2.3",
                " 1.2.3\n",
                "0.0.0",
                "999999.0.1",
                "1000000.0.0",
                "1.2",
                "01.2.3",
                "1.2.3-rc1",
                "v1.2.3",
                "",
                "1.2.3.4",
                "a.b.c",
            ]
        ],
        "tags": {
            t: (lambda v: list(v) if v else None)(update.tag_version(t))
            for t in ["v0.10.0", "v0.9.9", "0.1.0", "v1.2", "v01.2.3", "V1.2.3", "v1.2.3 "]
        },
        "platforms": [
            [s, m, update.platform_id(s, m)]
            for s, m in [
                ("Darwin", "arm64"),
                ("Darwin", "x86_64"),
                ("Windows", "AMD64"),
                ("Linux", "x86_64"),
                ("Linux", "aarch64"),
                ("FreeBSD", "amd64"),
            ]
        ],
        # "@" is written as {AT}: the leak scan reads user:pw@host as an email.
        "check_url": [{"feed": "real", "url": u.replace("@", "{AT}"), **outcome(real.check_url, u)} for u in urls]
        + [{"feed": "loopback", "url": u, **outcome(loop.check_url, u)} for u in loop_urls],
        "loopback": [
            {
                "base": b,
                **outcome(
                    lambda x: vars(Feed.loopback(x)) | {"allowed": sorted(Feed.loopback(x).allowed), "keys_file": None},
                    b,
                ),
            }
            for b in [
                "http://127.0.0.1:4000",
                "http://127.0.0.1:4000/",
                "http://localhost:8080",
                "http://10.0.0.1:80",
                "https://127.0.0.1:443",
                "http://127.0.0.1",
                "http://evil.com:80",
            ]
        ],
        "keys": key_files(),
        "signatures": signatures(),
        "manifests": [
            {"raw": b64(raw), **outcome(lambda x: parsed(update.parse_manifest(x)), raw)} for raw in MANIFESTS
        ],
        "pick": releases_cases(),
        "scenarios": scenarios(),
    }
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(out, indent=1, ensure_ascii=False) + "\n")


if __name__ == "__main__":
    main()
