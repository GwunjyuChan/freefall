"""scripts/rust_app.py: the Rust macOS app's .app layout and Info.plist."""

from __future__ import annotations

import importlib.util
import os
import plistlib
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("rust_app", ROOT / "scripts/rust_app.py")
assert spec and spec.loader
rust_app = importlib.util.module_from_spec(spec)
sys.modules["rust_app"] = rust_app
spec.loader.exec_module(rust_app)


def test_info_plist_keeps_the_usage_strings_and_names_the_variant():
    swift = plistlib.loads((ROOT / "app/Resources/Freefall-Info.plist").read_bytes())
    preview = rust_app.info_plist("preview")
    assert preview["CFBundleIdentifier"] == "ai.freefall.rust-app"
    assert preview["CFBundleName"] == preview["CFBundleDisplayName"] == "Freefall Rust"
    assert preview["CFBundleExecutable"] == "Freefall"
    for key in ("NSMicrophoneUsageDescription", "NSScreenCaptureUsageDescription", "NSAccessibilityUsageDescription"):
        assert preview[key] == swift[key]
    assert preview["LSUIElement"] is True
    assert preview["LSMinimumSystemVersion"] == swift["LSMinimumSystemVersion"]
    main = rust_app.info_plist("main")
    assert (main["CFBundleIdentifier"], main["CFBundleName"]) == ("ai.freefall.app", "Freefall")


def test_bundle_lays_out_the_app(tmp_path):
    exe = tmp_path / "freefall-app"
    exe.write_bytes(b"\xcf\xfa\xed\xfe binary")
    icon = tmp_path / "AppIcon.icns"
    icon.write_bytes(b"icns")
    out = tmp_path / "Freefall Rust.app"
    (out / "stale").mkdir(parents=True)
    rust_app.bundle(exe, out, "preview", icon=icon)
    assert not (out / "stale").exists(), "a rebuild starts clean"
    binary = out / "Contents/MacOS/Freefall"
    assert binary.read_bytes() == exe.read_bytes()
    if os.name != "nt":  # Windows has no executable bit
        assert binary.stat().st_mode & 0o111
    assert (out / "Contents/PkgInfo").read_text() == "APPL????"
    assert (out / "Contents/Resources/AppIcon.icns").read_bytes() == b"icns"
    info = plistlib.loads((out / "Contents/Info.plist").read_bytes())
    assert info["CFBundleIdentifier"] == "ai.freefall.rust-app"


def test_bundle_refuses_a_missing_binary_or_a_bad_name(tmp_path):
    with pytest.raises(SystemExit, match="no app binary"):
        rust_app.bundle(tmp_path / "nope", tmp_path / "X.app", "preview")
    exe = tmp_path / "freefall-app"
    exe.write_bytes(b"x")
    with pytest.raises(SystemExit, match="must end in .app"):
        rust_app.bundle(exe, tmp_path / "X", "preview")


def test_name_command(capsys):
    assert rust_app.main(["name", "--variant", "main"]) == 0
    assert capsys.readouterr().out.strip() == "Freefall"
