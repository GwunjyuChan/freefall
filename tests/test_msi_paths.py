"""Exercise the MSI staging step without a toolchain or downloads."""

import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

SCRIPT = Path("clients/windows/packaging/build-msi.ps1")


@pytest.mark.skipif(sys.platform != "win32" and not shutil.which("pwsh"), reason="needs PowerShell")
@pytest.mark.parametrize("checkout", ["plain", "build[2026]"])
def test_msi_uses_literal_checkout_paths(tmp_path, checkout):
    root = tmp_path / checkout
    script = root / SCRIPT
    script.parent.mkdir(parents=True)
    shutil.copyfile(Path(__file__).resolve().parents[1] / SCRIPT, script)
    exe = root / "clients/target/release/freefall-windows.exe"
    exe.parent.mkdir(parents=True)
    exe.write_bytes(b"fixture")
    brain = root / "rustfall/target/release/rustfall.exe"
    brain.parent.mkdir(parents=True)
    brain.write_bytes(b"brain fixture")
    (root / "LICENSE").write_text("license")
    (script.parent / "freefall-brain.cmd").write_text("@echo off")
    stage = script.parent / "out/stage"
    stage.mkdir(parents=True)
    stale = stage / "stale.txt"
    stale.touch()

    command = r"""
    $ErrorActionPreference = 'Stop'
    function cargo {
        $global:LASTEXITCODE = 0
        $exe = Join-Path $env:CHECKOUT 'clients\target\release\freefall-windows.exe'
        @{ reason = 'compiler-artifact'; target = @{ name = 'freefall-windows' }; executable = $exe } |
            ConvertTo-Json -Compress
    }
    function Select-String { throw 'stopped before the path check' }
    try {
        $script = Join-Path $env:CHECKOUT 'clients\windows\packaging\build-msi.ps1'
        & $script
    } catch {
        if ($_.Exception.Message -ne 'stopped before the path check') { throw }
        exit 0
    }
    exit 1
    """
    subprocess.run(
        [shutil.which("pwsh") or "powershell.exe", "-NoProfile", "-NonInteractive", "-Command", command],
        cwd=tmp_path,
        env={**os.environ, "CHECKOUT": str(root)},
        check=True,
        timeout=30,
    )
    assert not stale.exists()
    assert (stage / "bin" / exe.name).read_bytes() == b"fixture"
    assert (stage / "brain" / brain.name).read_bytes() == b"brain fixture"
