"""Write the on-device speech model catalog for Rustfall
(crates/rustfall-voice/src/speech_models.json) from the Python brain's
`local_speech.MODELS`, so both download the same pinned files.

Run from the repo root after changing src/freefall/audio/local_speech.py:

    PYTHONPATH=src python3 rustfall/scripts/gen_speech_models.py
"""

import json
from pathlib import Path

from freefall.audio import local_speech

OUT = Path(__file__).resolve().parent.parent / "crates" / "rustfall-voice" / "src" / "speech_models.json"


def main() -> None:
    models = [
        {
            "spec": spec,
            "folder": m.folder,
            "repo": m.repo,
            "revision": m.revision,
            "files": [
                {"name": name, "remote": remote, "size": size, "sha256": sha}
                for name, (remote, size, sha) in m.files.items()
            ],
            "kind": m.kind,
            "variant": m.variant,
            "languages": list(m.languages),
        }
        for spec, m in local_speech.MODELS.items()
    ]
    data = {
        "default": local_speech.DEFAULT,
        "rate": local_speech.RATE,
        "threads": local_speech.THREADS,
        "models": models,
    }
    OUT.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
