# Rustfall: the Freefall brain in Rust

Rustfall is the planned replacement for the Python brain in `src/freefall/`,
and later for the Swift macOS app in `app/`. It reads the same config file,
the same environment variables and the same keys, and keeps protocol v1
(`protocol/`), so the Windows and Linux clients in `clients/` and the macOS
app work with either brain.

This is milestone **M0**: the model layer and a dry-run planner on the
command line. Nothing in Rustfall captures the screen or posts input yet.

```
make test-rustfall                                   # every test, offline
cargo run --manifest-path rustfall/Cargo.toml -- run --provider fake:demo --text hi
```

## Commands

| Command | What it does |
|---|---|
| `rustfall run --provider SPEC --frame shot.png --text "..."` | Plans the task on a screenshot, turn after turn, and prints every command. Nothing is executed. |
| `rustfall models --provider ollama` | Lists the models the server actually has; for Ollama, which ones read images. |
| `rustfall models --provider openrouter\|vercel [--vision] [--tools] [--json] [--refresh]` | The public catalog, like `freefall models`: no key sent, cached 24 h in `data_dir/catalog/`, the stale copy (with its date) when offline, models from `tested_models.json` marked "tested with Freefall". `--json` is the shape the app's model picker reads. |
| `rustfall providers` | Lists every provider, built in and from config, with its format and base URL. |
| `rustfall doctor --provider SPEC` | Config files, key source, base URL, then one small request: does the model answer, does it read images, how fast. `--offline` sends nothing. |
| `rustfall serve --provider SPEC` | Listens for app sessions on ws://127.0.0.1:8765/v1/session (protocol v1), like `freefall serve`. Prints `PORT <n>` first (`--port 0` picks a free one); `--exit-with-stdin` ends it when its parent closes stdin. |

`run` options: `--platform macos|windows|linux` (default: this OS),
`--language zh` (ISO 639-1), `--max-turns`, `--max-tokens`. `--live` is
refused until Rustfall can act on the screen.

### English or Chinese

Rustfall's messages come in English or Simplified Chinese (中文).

- Command output: `--lang zh` (or `en`) on any command, or `ui_language = "zh"`
  in config.toml, or `FREEFALL_UI_LANGUAGE=zh`. Default: the system locale
  (`LC_ALL`, `LC_MESSAGES`, `LANG`), else English.
- App sessions: the app sends `ui_language` in `session.create` (e.g.
  `"zh-Hans"`) and gets error and notice texts in that language; without it
  the brain's own setting applies. `session.created` says which one is used.
  Error codes and the status labels ("Listening", "Thinking", ...) stay
  English on the wire: apps compare them and translate them for display.
- Translations live in one table, `crates/rustfall-config/src/i18n.rs`;
  text that is not in it (a model's or a provider's words) is shown as is.
  `notes --json` stays English for the app to read.

## Any model, local ones included

Every provider is one of four wire formats plus a base URL, an optional key
and a coordinate convention. There is no list of allowed models: the model
name after the colon goes to the server as written.

| Format | Built-in vendors |
|---|---|
| `openai-chat` | `ollama`, `lmstudio`, `vllm`, `openai-compatible`, `openrouter`, `deepseek`, `vercel` |
| `openai-responses` | `openai` |
| `anthropic` | `anthropic` |
| `gemini` | `gemini` |

Move a built-in vendor with `FREEFALL_<VENDOR>_BASE_URL` or `[base_urls]`,
as with the Python brain. Add any other server (llama.cpp server, SGLang, a
second Ollama, a gateway) in `~/.config/freefall/config.toml`:

```toml
[providers.mybox]
format = "openai-chat"            # openai-chat | openai-responses | anthropic | gemini
base_url = "http://127.0.0.1:8080/v1"
api_key_env = "MYBOX_API_KEY"     # optional; no key is sent when unset
vision = true                     # optional; false sends no screenshots
coordinate_space = "auto"         # optional: auto | pixels | norm1000
```

Then `rustfall run --provider mybox:any-model-name ...`. The Python brain
ignores `[providers]`, so one file serves both.

The safety rules for endpoints are the Python brain's: no credentials in a
base URL, and no cleartext `http://` to a host other than this machine unless
`FREEFALL_ALLOW_CLEARTEXT_BASE_URL=1` (use an SSH tunnel to a local port
instead). A `./freefall.toml` in the working directory cannot set providers,
base URLs or keys. Local servers are reached without a proxy and get no key.
Ollama's thinking is off by default (`[ollama] think` turns it on), as in the
Python brain.

## Layout

```
crates/rustfall-config   config.toml, environment, base URL checks (config.py)
crates/rustfall-llm      Provider trait, SSE, the four formats, fake, model lists, doctor probe,
                         redaction, Python-compatible regexes (providers/, redact.py)
crates/rustfall-brain    prompt and turn context, the line parser with keys, links, drawings and the
                         0-1000 grid, the safety gate, every decider (offline, OpenAI Decisions,
                         structured output on any model, Jev, Nemotron), the task store, the
                         dry-run loop, and the live planner loop with its input events,
                         display mapping, executor, clocks, kill switch and run log, element
                         tables, the instant-command grammar, Guide mode, routine recording and
                         replay (brain/, routines.py, elements.py, instant.py,
                         commands.py, draw.py, act/, safety/, decide/, tasks/, clock.py,
                         telemetry.py, capture/ring.py)
crates/rustfall-server  `serve`: WebSocket sessions, frames, task events, lines sent to the client
                         and acknowledged, confirmations, clocks; runs instant commands and
                         takes element tables, routine catalogs and the MCP control channel
                         (server/)
crates/rustfall-point   the pointer lane: dexter-server wire format, gestures to lines, the Dexter
                         client (point/)
crates/rustfall-voice   push to talk: speech to text (cloud services, a local Whisper server),
                         silence, transcript cleanup, stop words, on-device speech models:
                         catalog, verified downloads, recognition with ONNX Runtime (audio/)
crates/rustfall-mcp     `rustfall mcp`: the running brain's tools for MCP clients over stdio or
                         HTTP on 127.0.0.1 (mcp/)
crates/rustfall-live    Live mode: the always-on agent and its tools (act, find, check, say, draw,
                         task), frame pacing, spoken targets to points (accessibility tree,
                         choice question, grounder), the realtime providers (Gemini Live,
                         OpenAI Realtime, Qwen Omni) through the system proxy, the scripted
                         backend (live/)
crates/rustfall-update  `rustfall update check|download`: signed releases from GitHub (Ed25519
                         manifest, SHA-256 and size of the installer) (update.py)
crates/rustfall          the `rustfall` binary (cli.py)
scripts/gen_prompt_fixtures.py   the Python prompts as fixtures for the parity tests
scripts/gen_command_fixtures.py  the Python parser's results on a corpus of lines and streamed replies
scripts/gen_safety_rules.py      the safety, decider and redaction patterns, as Rust constants
scripts/gen_safety_fixtures.py   the Python gate's, decider's and redaction's results on a corpus
scripts/gen_decider_fixtures.py  the Python remote deciders' requests and reply parsing
scripts/gen_act_fixtures.py      the Python input events and display mapping on every parsed command
scripts/gen_element_fixtures.py  the Python element-table parsing and prompt lines
scripts/gen_instant_fixtures.py  the Python instant-command grammar and plans on a phrase corpus
scripts/gen_routine_fixtures.py  the Python routine steps, recordings and catalogs
scripts/gen_point_fixtures.py    the Python pointer lane's wire bytes, decoding, gestures and URL rules
scripts/gen_voice_fixtures.py    the Python transcript cleanup, stop words, audio helpers and STT requests
scripts/gen_app_notes_fixtures.py  the Python per-app notes store: names, caps, file format, cleanup
scripts/gen_mcp_fixtures.py      the Python MCP server's tool list (src/tools.json) and tool results
scripts/gen_live_fixtures.py     the Python Live target matching, choice question, act outcomes, audio
                                 helpers, prompt and tools
scripts/gen_realtime_fixtures.py the Python Gemini Live, OpenAI Realtime and Qwen Omni messages: URLs,
                                 setup, session updates, usage, events, image items
scripts/gen_update_fixtures.py   the Python updater: versions, allowed hosts, keys, signatures, the
                                 manifest schema, and whole check/download runs on a fake GitHub
scripts/fake_brain.sh            Rustfall in place of clients/scripts/fake_brain.py for the client tests
scripts/gen_unicode_tables.py    casefold and letter scripts from Python's unicodedata
```

The planner prompt and turn context are the Python brain's byte for byte:
`tests/prompt_parity.rs` compares them with fixtures written from the Python
code. The line parser is checked the same way: `tests/commands_parity.rs`
parses about 3,600 lines (every command-like string in the Python tests plus
seeded mutations) and 300 streamed replies, in pixels and on the 0-1000 grid,
with and without an element table, as a macOS and a Windows brain, and must
match the Python result exactly. The safety gate is checked the same way
(`tests/safety_parity.rs`): risk words, deny rules, field names and
redaction on about 2,000 texts (the Python safety tests' strings plus
lookalike letters, fullwidth forms, invisible characters and shell
obfuscation), and 1,400 gate cases with held keys, targets and scripted
deciders on macOS, Windows and Linux. The rules themselves are generated
from the Python code, and `rustfall_llm::pyre` keeps Python's meaning of
`\s`, `\w` and `\b`. The remote deciders are checked against the requests
the Python deciders send, captured with their HTTP clients patched out, and
against 800 replies (`tests/decider_parity.rs`). The task store uses the
Python schema, so both brains read the same `tasks.sqlite`. The input
events each command becomes, and the mapping from screenshot pixels to
display points, are checked against Python on every parsed command
(`tests/act_parity.rs`). The planner loop (`rustfall_brain::brain`) runs the
Python brain's own loop tests, ported: streaming dispatch, lines after done,
held keys released on cancel, the gate in live mode, the kill switch,
step_done and early done, asking the user, repeated actions, no-change
feedback, Background mode and letting go of a refused drag. `make ci-rust` fails when the fixtures are out of date
(`make rustfall-fixtures` rewrites them). Dependencies are pinned exactly and
locked, as in `clients/`.

## Try it on a Mac

```
curl --proto "=https" -sSf https://sh.rustup.rs | sh   # once: Rust
ollama pull qwen2.5vl:7b                          # any vision model
cargo run --manifest-path rustfall/Cargo.toml -- models --provider ollama
cargo run --manifest-path rustfall/Cargo.toml -- doctor --provider ollama:qwen2.5vl:7b
screencapture -x /tmp/shot.png
cargo run --manifest-path rustfall/Cargo.toml -- run --provider ollama:qwen2.5vl:7b \
  --frame /tmp/shot.png --text "open System Settings"
```

LM Studio: start its server, then use `lmstudio:<model id from rustfall models --provider lmstudio>`.

## Milestones

| | Scope |
|---|---|
| M0 (done) | Config, model layer (four formats, custom providers, model lists, doctor), prompt parity, dry-run `run` |
| M1 (done) | Full command parser (keys, links, drawings), coordinate grids, safety gate, offline decider, redaction; differential tests against the Python brain |
| M1c, M1d (done) | Remote deciders (any structured-output model, local ones included), the task store; the planner loop: streaming plan, gate, ordered dispatch, settle, verify done; input events and the executor |
| M2a (done) | `serve`: protocol v1 sessions over WebSocket, typed tasks, Insert, the client's acknowledgements, confirmations, held keys and focus the client reports, task events, clocks |
| M2b (done) | Instant commands ("scroll down", "next tab", "click": no model call) and accessibility element tables (`press #N`, `point` snapping to elements, app state for the done check); the Rust clients' end-to-end tests run against Rustfall in CI (`make e2e-rustfall`) |
| M2c (done) | Guide mode (answer, point and draw; never acts), routines (a finished task's element steps recorded, named routines replayed on the live element table without a model, then handed to the planner), the MCP control channel (`~/.freefall/control-PORT.sock`, a token file on Windows) |
| M2d (done) | The pointer lane: `point "..."` lines go to a dexter-server (protocol 106, msgpack over WebSocket), which streams back mouse steps that run as ordinary gated lines; `--pointer`, `FREEFALL_POINTER`, the doctor's probe |
| M3a (done) | Push to talk: cloud speech to text (OpenAI, Groq, Gemini, DeepSeek, any OpenAI-compatible server) or a Whisper server on 127.0.0.1 (audio stays on the machine), silence skipped, noise tags dropped, spoken stop words; the doctor's voice line |
| M3b (done) | Per-app notes (`rustfall notes`, the same ~/.freefall/app-notes.json as Freefall; sent only for the target or frontmost app) and the MCP server (`rustfall mcp`, stdio or `--http 127.0.0.1:PORT` with FREEFALL_MCP_TOKEN). MCP needs a running brain with a connected app: unlike `freefall mcp` it cannot capture the screen itself yet |
| i18n (done) | English and Simplified Chinese for app errors and notices (`ui_language` in `session.create`) and command output (`--lang`, `ui_language`, `FREEFALL_UI_LANGUAGE`); the Rust macOS app (M6) adds an English/中文 switch in Settings |
| M3c-1 (done) | Live mode's core: `live.start` / `live.stop`, the agent and its tools, frame pacing, target resolution (accessibility tree, choice question, any vision grounder), the scripted `fake:fixture` backend end to end |
| M3c-2 (done) | Live mode's realtime providers: Gemini Live (`gemini-live:gemini-4-live`, video at 1 fps, context compression, session resumption across `goAway` and dropped sockets), OpenAI Realtime (`openai-realtime:gpt-realtime-2.1`, still images with small changes sent as crops, old images deleted) and Qwen Omni (`qwen:qwen3.8-omni-flash-realtime`, experimental as in Freefall); remote hosts through the system or env proxy (HTTP CONNECT or SOCKS5), never a loopback host |
| M3d (done) | `rustfall update check` and `download` for the app's "Check for Updates...": the same signed feed, keys file, strict manifest, size cap and SHA-256 as `freefall update`; GitHub requests go through the system proxy when one is set |
| M3e-1 (done) | `rustfall speech-model install\|status\|remove`: the same catalog (generated from the Python brain), pinned revisions, SHA-256 checks, copy reuse and folders as `freefall speech-model`, the same lines for Settings > Voice; Cancel (SIGTERM) deletes the partial file. Until M3e-2, status starts with `needs-runtime` and `ready` means downloaded |
| M3e-2 (done) | On-device recognition (`--stt parakeet:v3`, `canary:180m-flash`, `whisper:small`, `whisper:turbo`): onnx-asr's NumPy features and decoding loops ported to Rust, run by ONNX Runtime loaded at run time (`FREEFALL_ONNXRUNTIME`, or next to the program); `serve` loads the model at start, the doctor says whether it can run, `speech-model status` reports `needs-runtime` like Python without the extra. Same transcripts as Python on the voice fixtures (opt-in test `local_models`) |
| M3f-1 (done) | Model catalogs: `rustfall models --provider openrouter\|vercel` with `--vision`, `--tools`, `--json`, `--refresh`; the same parsing, cache, stale fallback, tested marks and output as Python (fixtures from `gen_catalog_fixtures.py`). Unlike Python the request uses the system proxy when one is set |
| M3f-2 (done) | The ChatGPT plan: `--provider chatgpt:` (or `chatgpt:<model>`) plans through the user's own Codex CLI in app-server mode, locked down as in Python (only trusted install folders, trimmed environment, shell and every other tool off, every MCP server off and checked, read-only, ephemeral threads, one `freefall_commands` tool; anything else stops the step). `serve` starts the app-server when a session opens. `doctor` reports the Codex sign-in and the agent CLIs signed in on this computer (`codex`, `claude`, `agy`; categories only). Config `codex_bin`, `codex_effort`. Unix only, like Python. Tested against `tests/codex_stub.py` |
| M3f-3 (done) | Gemini Computer Use: `gemini-computer-use:<model>` (default `gemini-4-neon`) with the native `computerUse` tool, the 0-999 grid turned into screenshot pixels, every action mapped to command lines as in Python (unsupported or blocked ones become `say` lines), thinking level dropped once on HTTP 400. Live's default `grounder` now works. Key names moved to `rustfall_llm::keys` (the brain re-exports them). Fixtures from `gen_computer_use_fixtures.py` (every action on a Mac and on Windows, request bodies, whole streamed replies) |
| M3f-4/5 (done) | Realtime models as the planner: `openai-realtime:<model>` (or `realtime:`) and `gemini-live:<model>` as `--provider`, one turn per WebSocket as in Python (Gemini Live keeps its resumption handle for two hours and resumes a dropped socket; frames sent together past the first are dropped by its 1 fps cap). `rustfall replay [file\|runs/]` prints a run log with its timing table, and `serve --runs-dir DIR` (config `log_sessions`, `runs_dir`) writes one per app session. `rustfall bench --provider SPEC` pings a provider; `--frame PNG` times the JPEG the model sees (the app grabs the screen, so the grab is timed there; `bench live` needs the macOS app). Fixtures from `gen_realtime_planner_fixtures.py` (scripted sockets) and `gen_replay_fixtures.py` |
| M4 (done) | Installers ship Rustfall instead of the bundled Python. DMG: `Contents/Resources/brain/rustfall` plus `libonnxruntime.dylib` from the pinned onnxruntime wheel (SHA-256, the same wheel `scripts/brain-lock.txt` hashes); the app runs it first (`BrainLaunch.bundledRustfall`, no `-m freefall.cli`), and `check_dmg.sh` checks its `brain: ... (rustfall X, bundled in Freefall.app)` line. MSI: `brain\rustfall.exe`, built on every CI run now. AppImage: `usr/bin/rustfall` (system OpenSSL 3). `scripts/install.sh` builds it when cargo is there and records it in `brain.json` (`--python` skips it). `serve --stt-language` added |
| M5 (done) | macOS client core in Rust (`clients/macos`, `freefall-macos`): ScreenCaptureKit screenshots (full screen without our own windows; Private mode filtered to the bound app instance and masked), AXUIElement element tables and actions (no password values), CGEvent input (background: to the target process only; drive: HID), the user's keyboard layout, Esc twice from a listen-only CGEventTap. Pure rules tested on any OS; `make check-macos` lints the real backends from Linux; core `platform_of` knows `freefall-macos` |
| M6a (done) | The macOS app in Rust, part 1 (`clients/macos-app`, `freefall-app`): menu bar; starts the bundled Rustfall brain; any model (Ollama, LM Studio, vLLM, any OpenAI-compatible server with its own address and model name, or cloud); mode and sharing; English/中文 switch that applies at once (also sent as `ui_language`, which the Rust clients' core now supports) |
| M6b (done) | Push to talk on a global shortcut (⌃Space, or ⌃⇧Space where macOS holds it; Carbon hot keys), microphone to PCM16 24 kHz audio frames (the core client gains `send_audio` / `end_audio`), speech-to-text choice, ⇧⌘Space task box, overlay, permission menu and first-launch guide |
| M6c (this) | Settings window, API keys in the Keychain (shared with the Swift app), `.app`/DMG packaging and signing (`make rust-app`, `scripts/build_rust_app.sh`) |
| M6d | History, app notes, updates, Live, speech-model install, ChatGPT plan in the Rust app; then it replaces the Swift one |

Not yet: tool calls.
