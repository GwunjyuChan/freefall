"""Write what the Python brain hears in the voice fixtures with each
on-device speech model, for Rustfall's opt-in model test
(crates/rustfall-voice/tests/local_models.rs).

Needs the local-stt extra and the models (about 1.3 GB, `freefall
speech-model install <spec>`), so it is not part of `make rustfall-fixtures`.
Run from the repo root:

    FREEFALL_MODELS_DIR=... PYTHONPATH=src python3 rustfall/scripts/gen_speech_transcripts.py
"""

import json
import wave
from pathlib import Path

from freefall.audio import local_speech

ROOT = Path(__file__).resolve().parent.parent.parent
OUT = ROOT / "rustfall" / "crates" / "rustfall-voice" / "tests" / "fixtures" / "speech_transcripts.json"
SPECS = ("whisper:small", "canary:180m-flash", "parakeet:v3")


def main() -> None:
    files = sorted((ROOT / "tests" / "fixtures" / "voice").glob("*.wav")) + sorted(
        (ROOT / "tests" / "fixtures" / "voice-bench").glob("*.wav")
    )
    out = {}
    for spec in SPECS:
        if not local_speech.installed(spec):
            print(f"skipped {spec}: not downloaded")
            continue
        model = local_speech.Model(spec)
        heard = {}
        for f in files:
            with wave.open(str(f)) as w:
                heard[str(f.relative_to(ROOT))] = model.transcribe(w.readframes(w.getnframes()), w.getframerate())
        out[spec] = heard
    OUT.write_text(json.dumps(out, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
