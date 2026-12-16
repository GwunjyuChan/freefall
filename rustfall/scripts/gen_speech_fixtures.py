"""Write what Rustfall's on-device speech needs from onnx-asr and the
Python brain, and the parity cases for it (crates/rustfall-voice/):

- src/speech_fbanks.json: the mel filter banks onnx-asr's NumPy
  preprocessors use (nemo128, whisper80, whisper128), as sparse entries.
- tests/fixtures/speech_features.json: a short test signal, the features
  each preprocessor makes from it, local_speech's resampling, and which
  language a model is told.

Needs the local-stt extra (onnx-asr, numpy); without it this says so and
leaves the files as they are (CI's venv has only the dev extra). Run from the
repo root after changing src/freefall/audio/local_speech.py or the onnx-asr pin:

    PYTHONPATH=src python3 rustfall/scripts/gen_speech_fixtures.py
"""

from __future__ import annotations

import json
import os
from importlib.resources import as_file, files
from pathlib import Path

from freefall.audio import local_speech

try:
    import numpy as np
    import onnx_asr.preprocessors
    from onnx_asr.preprocessors.numpy_preprocessor import create_numpy_preprocessor
except ImportError:
    np = None

CRATE = Path(__file__).resolve().parent.parent / "crates" / "rustfall-voice"
BANKS = ("nemo128", "whisper80", "whisper128")


def f32(values) -> list[float]:
    return [float(v) for v in np.asarray(values, dtype=np.float32).ravel()]


def banks() -> dict:
    with (
        as_file(files(onnx_asr.preprocessors).joinpath("data").joinpath("fbanks.npz")) as file,
        np.load(file) as data,
    ):
        out = {}
        for name in BANKS:
            m = data[name]
            rows, cols = np.nonzero(m)
            out[name] = {
                "shape": list(m.shape),
                "entries": [[int(r), int(c), float(m[r, c])] for r, c in zip(rows, cols, strict=True)],
            }
        return out


def signal(n: int) -> np.ndarray:
    """A deterministic test signal: two tones, a ramp and a click, in float32."""
    t = np.arange(n, dtype=np.float64) / 16_000
    x = 0.3 * np.sin(2 * np.pi * 440 * t) + 0.2 * np.sin(2 * np.pi * 1234.5 * t) + 0.05 * (t * 7 % 1)
    x[n // 3] += 0.5
    # Round so the stored waveform is exactly what both sides read.
    return np.round(x, 6).astype(np.float32)


def features() -> dict:
    wave = signal(5_920)
    lens = np.array([len(wave)], dtype=np.int64)
    out = {"wave": f32(wave)}
    feats, flens = create_numpy_preprocessor("nemo128")(wave[None, :].copy(), lens)
    out["nemo128"] = {"shape": list(feats.shape), "lens": int(flens[0]), "values": f32(feats)}
    for name in ("whisper80", "whisper128"):
        feats, flens = create_numpy_preprocessor(name)(wave[None, :].copy(), lens)
        frames = 40  # the rest is the padding's constant
        out[name] = {
            "shape": list(feats.shape),
            "lens": int(flens[0]),
            "head": f32(feats[0, :, :frames]),
            "last": f32(feats[0, :, -1]),
        }
    return out


def resampling() -> list:
    """local_speech.Model.transcribe's resampling: PCM16 at a rate to 16 kHz float32."""
    cases = []
    rng = np.random.default_rng(7)
    for rate, n in ((24_000, 240), (48_000, 97), (8_000, 50), (44_100, 441), (16_000, 33)):
        pcm = rng.integers(-32768, 32767, n, dtype=np.int16)
        wave = pcm.astype(np.float32) / 32768
        if rate != local_speech.RATE and len(wave):
            at = np.arange(int(len(wave) * local_speech.RATE / rate)) * rate / local_speech.RATE
            wave = np.interp(at, np.arange(len(wave)), wave).astype(np.float32)
        cases.append({"rate": rate, "pcm": [int(v) for v in pcm], "wave": f32(wave)})
    return cases


def languages() -> list:
    cases = []
    supported = local_speech.MODELS["canary:180m-flash"].languages
    saved = {k: os.environ.get(k) for k in ("FREEFALL_SPEECH_LANGUAGE", "LANG")}
    try:
        for speech, lang in (
            ("", ""),
            ("fr", ""),
            ("de-CH", "en_US.UTF-8"),
            ("zh", "es_ES.UTF-8"),
            ("", "fr_FR"),
            ("ES", ""),
        ):
            for k, v in (("FREEFALL_SPEECH_LANGUAGE", speech), ("LANG", lang)):
                os.environ[k] = v
            cases.append(
                {
                    "env": {"FREEFALL_SPEECH_LANGUAGE": speech, "LANG": lang},
                    "language": local_speech.language(supported),
                }
            )
    finally:
        for k, v in saved.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v
    return cases


def main() -> None:
    if np is None:
        print("gen_speech_fixtures: skipped, the local-stt extra is not installed")
        return
    (CRATE / "src" / "speech_fbanks.json").write_text(
        json.dumps(banks(), separators=(",", ":")) + "\n", encoding="utf-8"
    )
    fixtures = CRATE / "tests" / "fixtures"
    fixtures.mkdir(parents=True, exist_ok=True)
    data = {"features": features(), "resampling": resampling(), "languages": languages()}
    (fixtures / "speech_features.json").write_text(json.dumps(data, separators=(",", ":")) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
