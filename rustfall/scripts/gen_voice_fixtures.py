"""Write the Python brain's push-to-talk helpers as fixtures for Rustfall's
parity tests (crates/rustfall-voice/tests/voice_parity.rs).

Run from the repo root after changing src/freefall/audio/:

    PYTHONPATH=src python3 rustfall/scripts/gen_voice_fixtures.py
"""

import array
import json
import os
import math
import random
from pathlib import Path

from freefall.audio.sources import resample
from freefall.audio.stt import (
    GeminiTranscription,
    LocalURLError,
    OpenAITranscription,
    loopback_url,
    make_stt,
    pcm_to_wav,
)
from freefall.audio.utterance import _STOP_WORDS, clean_transcript, heard_speech, is_stop
from freefall.audio.vad import rms_dbfs
from freefall.config import Config

OUT = Path(__file__).resolve().parent.parent / "crates" / "rustfall-voice" / "tests" / "fixtures"


def tone(rate, seconds, amp, freq=440.0, start=0.0):
    n = int(rate * seconds)
    s = array.array("h", [0] * n)
    for i in range(int(n * start), n):
        s[i] = int(amp * math.sin(2 * math.pi * freq * i / rate))
    return s.tobytes()


def pcm_cases(rng):
    cases = []
    for rate in (24000, 16000, 8000):
        for amp in (0, 1, 30, 50, 60, 100, 1000, 32767):
            cases.append((tone(rate, 0.07, amp), rate))
    cases.append((tone(24000, 0.5, 2000, start=0.95), 24000))  # speech only at the end
    cases.append((b"", 24000))
    cases.append((b"\x01", 24000))
    cases.append((b"\x00\x80" * 10, 24000))
    cases.append((bytes(rng.randrange(256) for _ in range(301)), 24000))
    cases.append((bytes(rng.randrange(256) for _ in range(5000)), 100))
    return cases


TRANSCRIPTS = [
    "",
    "   ",
    "[BLANK_AUDIO]",
    "[ Silence ]",
    "(coughing)",
    "*laughs*",
    "♪ ♪♫",
    "[music] open notes",
    "(Applause) Thank you.",
    "open  the\tsettings\n",
    "42",
    "...",
    "Ⅻ",
    "日本語のテキスト",
    "توقف",
    "[unclosed bracket text",
    "*a* *b* c",
    "(nested (inner) outer)",
    "word\u001fword",
    " spaced out　",
    "émigré ✓",
]

STOP_EXTRA = [
    "Stop.",
    "STOP!",
    "stop, stop",
    "stop stop stop",
    "stop stop stop stop",
    "stop the timer",
    "please stop",
    "ok please stop now",
    "hey freefall, stop",
    "stop please",
    "stop, bitte",
    "Arrête !",
    "arrête arrête",
    "s'il te plait arrête",
    "Para por favor",
    "Hör auf!",
    "Never mind.",
    "never-mind",
    "‘stop’",
    "Stop’",
    "توقّف",
    "من فضلك توقف",
    "停止。",
    "やめて！",
    "СТОП",
    "Отмена.",
    "[BLANK_AUDIO] stop",
    "(cough) stop (cough)",
    "stopp",
    "cancel order",
    "halt halt",
    "okay okay",
    "- stop -",
    "'stop'",
    "stop\u001fstop",
    "śtop",
    "",
]


def utterances():
    return {
        "clean": [{"text": t, "out": clean_transcript(t)} for t in TRANSCRIPTS],
        "stop": [{"text": t, "out": is_stop(t)} for t in sorted(_STOP_WORDS) + STOP_EXTRA + TRANSCRIPTS],
    }


def audio(rng):
    out = {"pcm": [], "resample": [], "wav": []}
    for pcm, rate in pcm_cases(rng):
        # log10 differs in the last bit between libms (macOS vs glibc): round
        # so the fixture is the same on every runner; the test allows 1e-9.
        rms = round(rms_dbfs(pcm), 9)
        out["pcm"].append({"pcm": pcm.hex(), "rate": rate, "rms": rms, "heard": heard_speech(pcm, rate)})
    for src, dst in ((24000, 16000), (16000, 24000), (44100, 16000), (16000, 16000), (8000, 16000), (24000, 7)):
        for n in (0, 1, 2, 7, 64):
            pcm = bytes(rng.randrange(256) for _ in range(2 * n))
            out["resample"].append({"pcm": pcm.hex(), "src": src, "dst": dst, "out": resample(pcm, src, dst).hex()})
    for pcm, rate in ((b"", 16000), (b"\x01\x02\x03\x04", 24000), (bytes(range(256)), 44100)):
        out["wav"].append({"pcm": pcm.hex(), "rate": rate, "out": pcm_to_wav(pcm, rate).hex()})
    return out


LOOPBACK = [
    "http://127.0.0.1:8178/v1",
    "http://127.0.0.1:8178/v1/",
    "http://127.0.0.1:8178",
    "https://127.0.0.2:9/v1",
    "http://[::1]:8178/v1",
    "http://localhost:8178/v1",
    "http://10.0.0.5:8178/v1",
    "http://whisper.example/v1",
    "ftp://127.0.0.1/v1",
    "127.0.0.1:8178/v1",
    "http:///v1",
    "http://user:pw" + chr(64) + "127.0.0.1:8178/v1",
]


def urls():
    out = []
    for url in LOOPBACK:
        try:
            out.append({"url": url, "ok": loopback_url(url)})
        except LocalURLError as exc:
            out.append({"url": url, "error": str(exc)})
    return out


def requests():
    out = {"openai": [], "gemini": []}
    for lang in ("", "es", "pt-BR", "AUTO", "zh_CN", "xx"):
        t = OpenAITranscription("gpt-4o-mini-transcribe", "k", "https://api.example.com/v1", "openai", lang)
        out["openai"].append({"language": lang, "form": t.form()})
        g = GeminiTranscription("models/gemini-x", "k", "https://g.example.com", lang)
        out["gemini"].append({"language": lang, "model": g.model, "prompt": g.prompt})
    g = GeminiTranscription("", "k", "https://g.example.com")
    out["gemini"].append({"language": None, "model": g.model, "prompt": g.prompt})
    return out


SPECS = [
    "fake:hello there",
    "fake",
    "openai:gpt-4o-mini-transcribe",
    "groq:whisper-large-v3",
    "openai-compatible:whisper",
    "whisper-local",
    "whisper-local:large-v3",
    "deepseek:asr",
    "gemini:gemini-3.5-flash-lite",
    "gemini",
]


def specs():
    out = []
    cfg = Config(stt_language="es")
    for spec in SPECS:
        s = make_stt(spec, cfg)
        out.append({"spec": spec, "name": s.name, "key_missing": bool(getattr(s, "key_missing", False))})
    return out


def main():
    # Keys from this machine must not decide key_missing.
    for name in list(os.environ):
        if name.endswith("_API_KEY") or name.startswith("FREEFALL_"):
            del os.environ[name]
    rng = random.Random(24000)
    OUT.mkdir(parents=True, exist_ok=True)
    data = {
        "utterance": utterances(),
        "audio": audio(rng),
        "loopback": urls(),
        "requests": requests(),
        "specs": specs(),
    }
    path = OUT / "voice.json"
    path.write_text(json.dumps(data, indent=1, ensure_ascii=False) + "\n")
    print(f"wrote {path}")


if __name__ == "__main__":
    main()
