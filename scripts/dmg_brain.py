"""Build helper for Freefall.dmg: the bundled brain, its signature, the notary plan.

Called by scripts/build_dmg.sh; each step is a subcommand so it can be run
and tested on its own:

    python3 scripts/dmg_brain.py fetch  --cache DIR                       download + verify ONNX Runtime
    python3 scripts/dmg_brain.py stage  --app APP --cache DIR --rustfall BIN   the brain into APP/Contents/Resources/brain
    python3 scripts/dmg_brain.py sign   --app APP [--identity ID]         sign the brain inside out, then the app
    python3 scripts/dmg_brain.py plan                                     which release steps the environment allows
    python3 scripts/dmg_brain.py lock                                     regenerate scripts/brain-lock.txt (needs uv)
    python3 scripts/dmg_brain.py leaks  --app APP                         fail if the build root or home folder is inside APP

The brain is Rustfall (rustfall/), one native binary built by build_dmg.sh
with --locked. Next to it goes ONNX Runtime for on-device speech: the
library from the pinned onnxruntime wheel on PyPI, checked by SHA-256 (the
same wheel scripts/brain-lock.txt hashes). No Python ships in the app.
Nothing here uploads anything; notarization runs only from build_dmg.sh and
only when its credentials are set.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import plistlib
import re
import shutil
import subprocess
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# ---------------------------------------------------------------- the pin
# ONNX Runtime for on-device speech, from the onnxruntime wheel pinned in
# pyproject.toml (local-stt). Bump with that pin: the hash must be one that
# scripts/brain-lock.txt lists for it.
ORT = {
    "version": "1.23.2",
    "wheel": "onnxruntime-1.23.2-cp313-cp313-macosx_13_0_arm64.whl",
    "sha256": "2ff531ad8496281b4297f32b83b01cdd719617e2351ffe0dba5684fb283afa1f",
    "url": "https://files.pythonhosted.org/packages/3d/41/fba0cabccecefe4a1b5fc8020c44febb334637f133acefc7ec492029dd2c/"
    "onnxruntime-1.23.2-cp313-cp313-macosx_13_0_arm64.whl",
    "member": "onnxruntime/capi/libonnxruntime.1.23.2.dylib",
}

LOCK = ROOT / "scripts" / "brain-lock.txt"  # every wheel the Python brain installs, by SHA-256
BRAIN_DIR = "Contents/Resources/brain"  # inside Freefall.app
BRAIN_EXE = "rustfall"  # inside BRAIN_DIR; BrainLaunch.swift uses the same path
ORT_LIB = "libonnxruntime.dylib"  # next to the brain, where Rustfall looks for it
PY_MINOR = "3.13"  # the Python the lock is resolved for


def log(msg: str) -> None:
    print(f"    {msg}", flush=True)


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


# ---------------------------------------------------------------- fetch
def fetch(cache: Path) -> Path:
    """The pinned onnxruntime wheel, downloaded once into `cache` and verified
    on every use. A mismatch deletes the file and stops the build."""
    cache.mkdir(parents=True, exist_ok=True)
    dest = cache / ORT["wheel"]
    if not dest.exists():
        log(f"downloading {ORT['wheel']}")
        tmp = dest.with_suffix(".part")
        # macOS curl uses the system trust store; https only.
        subprocess.run(
            [
                "curl",
                "-fsSL",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--retry",
                "2",
                "-o",
                str(tmp),
                ORT["url"],
            ],
            check=True,
        )
        tmp.rename(dest)
    got = sha256(dest)
    if got != ORT["sha256"]:
        dest.unlink()
        raise SystemExit(f"error: {ORT['wheel']} has SHA-256 {got}, expected {ORT['sha256']}; deleted it")
    log(f"ONNX Runtime {ORT['version']} wheel sha256 ok")
    return dest


def check_ort_pin(lock_text: str) -> None:
    """The wheel is the one the hash lock pins for onnxruntime."""
    version, hashes = parse_lock(lock_text).get("onnxruntime", ("", []))
    if version != ORT["version"] or ORT["sha256"] not in hashes:
        raise SystemExit(
            f"error: ORT in scripts/dmg_brain.py ({ORT['version']}) is not the onnxruntime wheel "
            f"{LOCK.name} pins ({version or 'none'}): bump them together"
        )


# ---------------------------------------------------------------- pins
def _norm(name: str) -> str:
    return re.sub(r"[-_.]+", "-", name).lower()


# Extras the DMG brain ships with. local-stt: on-device speech (public #115);
# shipped here, hashed in the lock, so nothing installs packages at runtime.
BRAIN_EXTRAS = ("local-stt",)


def pinned(pyproject: Path, build: bool = False) -> dict[str, str]:
    """Exact pins of the brain's runtime dependencies and BRAIN_EXTRAS (name ->
    version), or with build=True of its build backend (build-system.requires)."""
    import tomllib

    data = tomllib.loads(pyproject.read_text())
    if build:
        deps = data["build-system"]["requires"]
    else:
        extras = data["project"].get("optional-dependencies", {})
        deps = data["project"]["dependencies"] + [d for name in BRAIN_EXTRAS for d in extras[name]]
    out = {}
    for d in deps:
        spec = d.split(";")[0].strip()
        m = re.fullmatch(r"([A-Za-z0-9_.\-]+)==([A-Za-z0-9_.+\-]+)", spec)
        if not m:
            raise SystemExit(f"error: dependency {spec!r} is not pinned to an exact version")
        out[_norm(m.group(1))] = m.group(2)
    return out


def parse_lock(text: str) -> dict[str, tuple[str, list[str]]]:
    """A pip hash lock (`name==version \\` then `--hash=sha256:...` lines):
    name -> (version, sha256 hashes)."""
    out: dict[str, tuple[str, list[str]]] = {}
    current = None
    for raw in text.splitlines():
        line = raw.split("#", 1)[0].strip().rstrip("\\").strip()
        if not line:
            continue
        m = re.fullmatch(r"([A-Za-z0-9_.\-]+)==([A-Za-z0-9_.+\-]+)", line)
        if m:
            current = _norm(m.group(1))
            out[current] = (m.group(2), [])
            continue
        h = re.fullmatch(r"--hash=sha256:([0-9a-f]{64})", line)
        if h and current:
            out[current][1].append(h.group(1))
            continue
        raise SystemExit(f"error: unexpected line in {LOCK.name}: {raw!r}")
    return out


def check_lock(lock: dict[str, tuple[str, list[str]]], pins: dict[str, str]) -> None:
    """The lock holds exactly the pins (same versions), each with a hash."""
    problems = [
        f"{n}: lock {lock[n][0] if n in lock else 'missing'}, pinned {v}"
        for n, v in pins.items()
        if lock.get(n, ("",))[0] != v
    ]
    problems += [f"{n}: in the lock but not pinned" for n in lock if n not in pins]
    problems += [f"{n}: no sha256 hash" for n, (_, hashes) in lock.items() if not hashes]
    if problems:
        raise SystemExit(
            f"error: {LOCK.name} does not match pyproject.toml (run: python3 scripts/dmg_brain.py lock): "
            + "; ".join(problems)
        )


def write_lock(root: Path = ROOT) -> None:
    """Regenerate scripts/brain-lock.txt from pyproject.toml's exact pins with
    uv (hashes from PyPI only, no config files, no resolution of extra deps)."""
    pins = pinned(root / "pyproject.toml") | pinned(root / "pyproject.toml", build=True)
    work = root / "build" / "dmg" / "lock"
    work.mkdir(parents=True, exist_ok=True)
    req = work / "in.txt"
    req.write_text("".join(f"{n}=={v}\n" for n, v in sorted(pins.items())))
    env = dict(os.environ, UV_CONFIG_FILE=os.devnull, UV_NO_CONFIG="1")
    subprocess.run(
        [
            "uv",
            "pip",
            "compile",
            str(req),
            "--generate-hashes",
            "--no-deps",
            "--python-version",
            PY_MINOR,
            "--python-platform",
            "aarch64-apple-darwin",
            "--index-url",
            "https://pypi.org/simple",
            "--no-header",
            "--no-annotate",
            "--quiet",
            "-o",
            str(LOCK),
        ],
        check=True,
        env=env,
    )
    check_lock(parse_lock(LOCK.read_text()), pins)
    log(f"wrote {LOCK.relative_to(root)} ({len(pins)} packages with hashes)")


# ---------------------------------------------------------------- stage
def git_head(root: Path) -> str:
    try:
        return subprocess.run(
            ["git", "-C", str(root), "rev-parse", "HEAD"], capture_output=True, text=True, check=True
        ).stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        return ""


def stage(app: Path, cache: Path, rustfall: Path, root: Path = ROOT) -> Path:
    """The brain into the app: the Rustfall binary and ONNX Runtime next to it."""
    check_ort_pin(LOCK.read_text())
    wheel = fetch(cache)
    brain = app / BRAIN_DIR
    shutil.rmtree(brain, ignore_errors=True)
    brain.mkdir(parents=True)
    exe = brain / BRAIN_EXE
    shutil.copyfile(rustfall, exe)
    exe.chmod(0o755)
    with zipfile.ZipFile(wheel) as z:
        (brain / ORT_LIB).write_bytes(z.read(ORT["member"]))
        # Its license and notices ship with it.
        (brain / "onnxruntime-LICENSE.txt").write_bytes(z.read("onnxruntime/LICENSE"))
        (brain / "onnxruntime-ThirdPartyNotices.txt").write_bytes(z.read("onnxruntime/ThirdPartyNotices.txt"))
    manifest = {
        "brain": BRAIN_EXE,
        "freefall": {"version": _project_version(root), "commit": git_head(root)},
        "onnxruntime": {k: ORT[k] for k in ("version", "wheel", "sha256", "url")},
    }
    (brain / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    smoke(exe)
    return brain


def _project_version(root: Path) -> str:
    import tomllib

    return tomllib.loads((root / "pyproject.toml").read_text())["project"]["version"]


def _path_needles(*paths: str) -> list[bytes]:
    """Each path as given and resolved; never "" or "/", which match everything."""
    out: list[bytes] = []
    for path in paths:
        for p in (path, os.path.realpath(path) if path else ""):
            b = p.rstrip("/").encode()
            if len(b) > 1 and b not in out:
                out.append(b)
    return out


def root_needles(root: Path = ROOT) -> list[bytes]:
    """The build root: it may not appear in any shipped file."""
    return _path_needles(str(root))


def home_needles(home: str | None = None) -> list[bytes]:
    """The home folder: it may not appear in any file we build (own_files)."""
    return _path_needles(home if home is not None else os.environ.get("HOME", ""))


def leak_needles(root: Path = ROOT, home: str | None = None) -> list[bytes]:
    """The build root and the home folder, both as given and resolved."""
    return root_needles(root) + [n for n in home_needles(home) if n not in root_needles(root)]


def _files(top: Path) -> list[Path]:
    return [p for p in top.rglob("*") if p.is_file() and not p.is_symlink()] if top.is_dir() else []


def own_files(app: Path) -> list[Path]:
    """The files we build: everything in the app but ONNX Runtime and its
    texts (built by Microsoft, on machines whose home folder may match a CI
    runner's). Stops when a group is missing, so a renamed folder cannot
    empty the check."""
    contents = app / "Contents"
    brain = app / BRAIN_DIR
    theirs = {brain / ORT_LIB, brain / "onnxruntime-LICENSE.txt", brain / "onnxruntime-ThirdPartyNotices.txt"}
    files = [p for p in _files(contents) if p not in theirs]
    binaries = [p for p in files if contents / "MacOS" in p.parents]
    missing = [
        name
        for name, group in (("app binaries in Contents/MacOS", binaries), ("the brain", [brain / BRAIN_EXE]))
        if not all(p.is_file() for p in group) or not group
    ]
    if missing:
        raise SystemExit(f"error: leak check cannot find our own files in {app}: " + ", ".join(missing))
    return files


def leaks(app: Path, needles: list[bytes], own_needles: list[bytes] | None = None) -> list[str]:
    """Files under `app` that contain any of `needles`, and with `own_needles`,
    files we build (own_files) that contain one of those (relative paths)."""
    own = set(own_files(app)) if own_needles else set()
    found = []
    for p in sorted(app.rglob("*")):
        if p.is_symlink() or not p.is_file():
            continue
        data = p.read_bytes()
        if any(n in data for n in needles) or (p in own and any(n in data for n in own_needles or [])):
            found.append(str(p.relative_to(app)))
    return found


def smoke(exe: Path) -> None:
    """The staged brain runs with no outside tools and finds its ONNX Runtime."""
    env = {"PATH": "/usr/bin:/bin", "HOME": os.environ.get("HOME", "/")}
    out = subprocess.run([exe, "--version"], capture_output=True, text=True, env=env, cwd="/")
    if out.returncode != 0:
        raise SystemExit(f"error: the staged brain did not run:\n{out.stderr[-2000:]}")
    found = subprocess.run([exe, "speech-model", "status"], capture_output=True, text=True, env=env, cwd="/")
    if "needs-runtime" in found.stdout:
        raise SystemExit(f"error: the staged brain does not find {ORT_LIB} next to it:\n{found.stdout[-2000:]}")
    log(f"smoke ok ({out.stdout.strip()}, ONNX Runtime found)")


# ---------------------------------------------------------------- sign
MACHO_MAGIC = {b"\xcf\xfa\xed\xfe", b"\xce\xfa\xed\xfe", b"\xca\xfe\xba\xbe", b"\xfe\xed\xfa\xcf"}


def is_macho(path: Path) -> bool:
    if path.is_symlink() or not path.is_file():
        return False
    with open(path, "rb") as f:
        return f.read(4) in MACHO_MAGIC


def macho_files(brain: Path) -> tuple[list[Path], list[Path]]:
    """(libraries, executables) inside the brain, libraries deepest first:
    codesign wants nested code signed before what loads it."""
    libs, exes = [], []
    for p in sorted(brain.rglob("*"), key=lambda p: (-len(p.parts), str(p))):
        if not is_macho(p):
            continue
        (libs if p.suffix in (".dylib", ".so") else exes).append(p)
    return libs, exes


def brain_entitlements(adhoc: bool, out_dir: Path) -> Path:
    """The brain's own entitlements. With a Developer ID every library shares
    the team ID, so library validation stays on; an ad-hoc signature has no
    team ID, so the ad-hoc build turns it off for the brain only."""
    base = plistlib.loads((ROOT / "app/Resources/Brain.entitlements").read_bytes())
    if adhoc:
        base["com.apple.security.cs.disable-library-validation"] = True
    out_dir.mkdir(parents=True, exist_ok=True)
    path = out_dir / ("Brain-adhoc.entitlements" if adhoc else "Brain.entitlements")
    path.write_bytes(plistlib.dumps(base))
    return path


def codesign_args(identity: str | None, entitlements: Path | None = None) -> list[str]:
    args = ["codesign", "--force", "--options", "runtime"]
    if identity:
        args += ["--timestamp", "--sign", identity]
    else:
        args += ["--sign", "-"]
    if entitlements:
        args += ["--entitlements", str(entitlements)]
    return args


def sign(app: Path, identity: str | None, work: Path) -> None:
    brain = app / BRAIN_DIR
    libs, exes = macho_files(brain)
    ents = brain_entitlements(identity is None, work)
    for chunk in range(0, len(libs), 64):
        subprocess.run(
            codesign_args(identity) + [str(p) for p in libs[chunk : chunk + 64]],
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
    subprocess.run(codesign_args(identity, ents) + [str(p) for p in exes], check=True, stderr=subprocess.DEVNULL)
    app_ents = ROOT / "app/Resources/Freefall.entitlements"
    subprocess.run(codesign_args(identity, app_ents) + [str(app)], check=True, stderr=subprocess.DEVNULL)
    subprocess.run(["codesign", "--verify", "--strict", "--deep", str(app)], check=True)
    log(
        f"signed {len(libs)} libraries, {len(exes)} brain executables and the app "
        f"({'Developer ID' if identity else 'ad-hoc'}, hardened runtime)"
    )


# ---------------------------------------------------------------- plan
def plan(env: dict[str, str]) -> dict:
    """What build_dmg.sh can do with this environment. Never prints values.

    FREEFALL_SIGN_ID              "Developer ID Application: Name (TEAMID)" in the login keychain
    FREEFALL_NOTARY_PROFILE       a notarytool keychain profile (xcrun notarytool store-credentials NAME)
    or FREEFALL_NOTARY_KEY, FREEFALL_NOTARY_KEY_ID, FREEFALL_NOTARY_ISSUER
                             an App Store Connect API key file (.p8), its key id and issuer id
    """
    identity = env.get("FREEFALL_SIGN_ID", "").strip()
    profile = env.get("FREEFALL_NOTARY_PROFILE", "").strip()
    key = [env.get(k, "").strip() for k in ("FREEFALL_NOTARY_KEY", "FREEFALL_NOTARY_KEY_ID", "FREEFALL_NOTARY_ISSUER")]
    notary: list[str] = []
    missing: list[str] = []
    if profile:
        notary = ["--keychain-profile", profile]
    elif all(key):
        notary = ["--key", key[0], "--key-id", key[1], "--issuer", key[2]]
    elif any(key):
        names = ("FREEFALL_NOTARY_KEY", "FREEFALL_NOTARY_KEY_ID", "FREEFALL_NOTARY_ISSUER")
        missing = [n for n, v in zip(names, key) if not v]
    else:
        missing = ["FREEFALL_NOTARY_PROFILE (or FREEFALL_NOTARY_KEY, FREEFALL_NOTARY_KEY_ID, FREEFALL_NOTARY_ISSUER)"]
    if not identity:
        return {
            "mode": "adhoc",
            "identity": "",
            "notary": [],
            "why": "FREEFALL_SIGN_ID is not set: ad-hoc signature, notarization skipped",
        }
    if not notary and any(key):
        # Half a notary setup is a mistake, not a choice: stop instead of
        # shipping an un-notarized build that looks like a release.
        return {
            "mode": "error",
            "identity": identity,
            "notary": [],
            "why": "notary key partly set, missing "
            + ", ".join(missing)
            + " (set all three, or FREEFALL_NOTARY_PROFILE, or none)",
        }
    if not notary:
        return {
            "mode": "signed",
            "identity": identity,
            "notary": [],
            "why": "missing " + ", ".join(missing) + ": Developer ID signature, notarization skipped",
        }
    return {"mode": "notarize", "identity": identity, "notary": notary, "why": "Developer ID, notarize and staple"}


# ---------------------------------------------------------------- main
def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    f = sub.add_parser("fetch")
    f.add_argument("--cache", type=Path, required=True)
    s = sub.add_parser("stage")
    s.add_argument("--app", type=Path, required=True)
    s.add_argument("--cache", type=Path, required=True)
    s.add_argument("--rustfall", type=Path, required=True)
    g = sub.add_parser("sign")
    g.add_argument("--app", type=Path, required=True)
    g.add_argument("--identity", default="")
    g.add_argument("--work", type=Path, required=True)
    p = sub.add_parser("plan")
    p.add_argument("--field", choices=["mode", "identity", "notary", "why"])
    sub.add_parser("lock")
    k = sub.add_parser("leaks")
    k.add_argument("--app", type=Path, required=True)
    a = ap.parse_args(argv)
    for name in ("app", "cache", "work", "rustfall"):
        if getattr(a, name, None) is not None:
            setattr(a, name, getattr(a, name).resolve())
    if a.cmd == "fetch":
        fetch(a.cache)
    elif a.cmd == "stage":
        stage(a.app, a.cache, a.rustfall)
    elif a.cmd == "sign":
        sign(a.app, a.identity or None, a.work)
    elif a.cmd == "lock":
        write_lock()
    elif a.cmd == "leaks":
        found = leaks(a.app, root_needles(), home_needles())
        if found:
            raise SystemExit(
                "error: build paths (the build root, or the home folder in our own files) inside the app:\n  "
                + "\n  ".join(found[:20])
            )
        log("no build paths inside the app (build root in every file, home folder in ours; as given and resolved)")
    else:
        pl = plan(dict(os.environ))
        if a.field == "notary":
            print("\n".join(pl["notary"]))
        elif a.field:
            print(pl[a.field])
        else:
            print(json.dumps({k: v for k, v in pl.items() if k != "notary"}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
