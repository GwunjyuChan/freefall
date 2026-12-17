"""Lay out the Rust macOS app (clients/macos-app, `freefall-app`) as a .app.

    rust_app.py bundle --exe target/release/freefall-app --out "build/rust-app/Freefall Rust.app" [--variant preview]
    rust_app.py name [--variant preview]     print the .app name

The Info.plist comes from the Swift app's (app/Resources/Freefall-Info.plist:
the same usage strings for the screen, microphone and Accessibility prompts,
LSUIElement, macOS 14), with the bundle name and identifier of the variant:

    preview   "Freefall Rust", ai.freefall.rust-app: installs next to the Swift
              app, with its own privacy permissions
    main      "Freefall", ai.freefall.app: takes the Swift app's place

The brain goes in with scripts/dmg_brain.py stage, the signature with
dmg_brain.py sign (scripts/build_rust_app.sh runs all of it on a Mac).
Pure Python, so the layout is tested on any OS (tests/test_rust_app.py).
"""

from __future__ import annotations

import argparse
import plistlib
import shutil
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SWIFT_PLIST = ROOT / "app/Resources/Freefall-Info.plist"
ICON = ROOT / "app/Resources/AppIcon.icns"
EXECUTABLE = "Freefall"

VARIANTS = {
    "preview": {"name": "Freefall Rust", "id": "ai.freefall.rust-app"},
    "main": {"name": "Freefall", "id": "ai.freefall.app"},
}


def info_plist(variant: str, base: Path = SWIFT_PLIST) -> dict:
    """The Swift app's Info.plist with this variant's name and identifier."""
    v = VARIANTS[variant]
    with base.open("rb") as f:
        info = plistlib.load(f)
    info.update(
        {
            "CFBundleExecutable": EXECUTABLE,
            "CFBundleName": v["name"],
            "CFBundleDisplayName": v["name"],
            "CFBundleIdentifier": v["id"],
        }
    )
    return info


def bundle(exe: Path, out: Path, variant: str, icon: Path = ICON) -> Path:
    """Contents/MacOS/Freefall, Info.plist, PkgInfo and the icon; replaces `out`."""
    if not exe.is_file():
        raise SystemExit(f"error: no app binary at {exe} (cargo build -p freefall-mac-app first)")
    if out.suffix != ".app":
        raise SystemExit(f"error: {out} must end in .app")
    if out.exists():
        shutil.rmtree(out)
    macos = out / "Contents/MacOS"
    res = out / "Contents/Resources"
    macos.mkdir(parents=True)
    res.mkdir(parents=True)
    shutil.copy2(exe, macos / EXECUTABLE)
    (macos / EXECUTABLE).chmod(0o755)
    with (out / "Contents/Info.plist").open("wb") as f:
        plistlib.dump(info_plist(variant), f)
    (out / "Contents/PkgInfo").write_text("APPL????")
    if icon.is_file():
        shutil.copy2(icon, res / icon.name)
    return out


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("bundle")
    b.add_argument("--exe", type=Path, required=True)
    b.add_argument("--out", type=Path, required=True)
    b.add_argument("--variant", choices=sorted(VARIANTS), default="preview")
    n = sub.add_parser("name")
    n.add_argument("--variant", choices=sorted(VARIANTS), default="preview")
    a = ap.parse_args(argv)
    if a.cmd == "name":
        print(VARIANTS[a.variant]["name"])
    else:
        print(bundle(a.exe.resolve(), a.out.resolve(), a.variant))
    return 0


if __name__ == "__main__":
    sys.exit(main())
