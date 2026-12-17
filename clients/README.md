# Freefall clients for Windows, Linux and macOS (Rust)

Rust workspace: `core` (shared, OS-neutral), `windows`, `linux`, `macos`,
`macos-app`. The shipping macOS client is still the Swift package in `app/`;
`macos` is its Rust core (Rustfall M5) and `macos-app` the Rust menu-bar app
on top of it (M6, in progress).
Layout, technology choice and first tasks: `MONOREPO.md`.

```
make test-clients       # every Rust test, plus end-to-end runs against the real brain with the fake model
make test-windows       # Windows crate only
make check-windows      # type-check the real Windows backends from any OS (needs the msvc target in rustup)
make test-linux         # Linux crate only
make check-linux        # type-check the Linux backends for x86_64 Linux from any OS (rustup target)
make test-macos-rust    # macOS crate only (pure rules, any OS)
make check-macos        # type-check and lint the real macOS backends for Apple silicon from any OS (rustup target)
make e2e-linux          # Linux only: real backends against Xvfb, at-spi2-core and GTK windows
make appimage-linux     # Linux x86_64 only: AppImage with the Rustfall brain (never published)
make build-clients      # release binaries
```

The Windows client's real backends, its fixture app, end-to-end test and MSI
packaging: `windows/README.md`.

Every test runs on any OS: the OS seams (`core/src/backend.rs`: capture,
accessibility, input, process identity) have fakes (`core/src/fakes.rs`) that
never capture the real screen or touch the real pointer or keyboard. The
end-to-end tests start the brain with the scripted fake model
(`scripts/fake_brain.py`, loopback only, no key) when `FREEFALL_PYTHON` points
at a Python with the brain installed; `make test-clients` sets it.

Try a client against a local brain, with the fakes:

```
cargo run --manifest-path clients/Cargo.toml -p freefall-linux -- --fake --text "show me a dry run"
```

Modes: dry-run (the default), background, guide (explain, point and draw;
the client refuses every acting command itself) and drive (needs the app's
consent flow, so the headless binaries refuse it).

## Linux client

```
freefall-linux [--brain URL] [--text TEXT] [--mode dry-run|background|guide] [--private NAME|pid:N]
```

| Part | X11 | Wayland |
|---|---|---|
| Full screen (default) | root window, RandR monitors | ScreenCast portal, monitor source, PipeWire (`pipewire` feature) |
| Private mode (fail closed) | the target's own window pixmaps (Composite) on a black frame; windows by `_NET_WM_PID` plus /proc start time; a window shows only after Damage reports the app redrew all of it since its pixmap was made (first redirect, map, resize) | ScreenCast portal, window source (the compositor streams that one window) |
| Accessibility (Private mode only) | AT-SPI over zbus, only connections whose pid (and start time) is the target, checked again for every bus name met while walking; password text never read; full-screen runs never touch AT-SPI | same |
| Background mode | AT-SPI Action (a press-like action only, never "action 0"), EditableText, Component.GrabFocus; pointer and keyboard untouched; coordinate input refused | same |
| Drive mode | XTest (refused while the user holds a modifier) | RemoteDesktop portal |
| Esc twice | XInput2 raw events; XTest input is tagged as the agent's | GlobalShortcuts portal stop shortcut (default Super+Esc), stops everything at once; counts only when the compositor reports the keys it bound |

Background mode needs a working stop monitor: without one (no XInput2, or a
stop shortcut the compositor did not bind) only dry-run and guide run.
Portal calls time out (10 s for a call, 120 s for a dialog answer).

`--private NAME` matches /proc comm, the executable name, X11 WM_CLASS or the
AT-SPI application name; two running instances are refused (use `pid:N`).
The client sends `platform: "linux"` in session.create (the core derives it
from the client name).

What has run where:

- macOS: every pure part (pixels and JPEG, window ownership, paint tracking,
  the AT-SPI walk over a scripted bus, key maps, XInput2 mapping, portal
  parsing, target resolution, the stop-monitor rule) is unit-tested;
  `make check-linux` type-checks and clippy-checks all Linux code except the
  `pipewire` module.
- Real Linux (Ubuntu 24.04, Xvfb, throwaway machine): `scripts/e2e.sh`
  passes, and `pw.rs` type-checks against libpipewire. The Wayland portals
  at runtime have not run; the AppImage script has run there (see the PR).
- Wayland Private mode: the portal does not say which process owns the
  window the user picked, so the binding is the user's pick in the dialog.

## macOS client (Rust)

```
freefall-macos [--brain URL] [--text TEXT] [--mode dry-run|background|guide] [--private NAME|pid:N]
```

macOS 14 or later. The terminal (or app) running it needs Screen Recording;
Private mode and background mode also need Accessibility, and the input tap
Accessibility or Input Monitoring.

| Part | How |
|---|---|
| Full screen (default) | ScreenCaptureKit screenshot of display 1 (`SCScreenshotManager`), Freefall's own windows left out by the filter |
| Private mode (fail closed) | a filter that includes only the bound app instance (`includingApplications:`, pid plus kernel start time checked before every frame), then masked to the target's normal on-screen windows; no window means no frame |
| Accessibility (Private mode only) | AXUIElement walk of the target's windows; a child of another process is skipped with its subtree; password fields (AXSecureTextField) never listed and their value never read |
| Background mode | CGEvent posted to the target process only (`CGEventPostToPid`, window number in fields 91/92 so clicks route), held modifiers carried as flags; elements through AXPress, AXFocused, AXSelectedText / AXValue |
| Drive mode | CGEvent to the HID stream (refused by the headless binary, as on Windows and Linux) |
| Keys | the user's layout from Text Input Sources and UCKeyTranslate (AZERTY "a" is not code 0), ANSI positions as fallback; text as Unicode key events |
| Esc twice | listen-only CGEventTap on its own thread; the agent's events carry `EVENT_TAG` in kCGEventSourceUserData and are ignored |

`--private NAME` matches the app name, bundle identifier or executable
name ScreenCaptureKit and `proc_pidpath` report. The client sends
`platform: "macos"`.

What has run where: every pure part (key maps and layouts, event planning
including double clicks and drags, tap event mapping, windows, pixels and
masking, the accessibility walk over a scripted tree, target resolution) is
unit-tested on Linux; `make check-macos` type-checks and lints the real
backends from Linux, and CI builds and tests the crate on macOS. The real
backends have not yet run against a live macOS desktop.

## macOS app (Rust, `macos-app`)

`freefall-app` is a menu-bar app (no Dock icon) on the `macos` crate:

- Starts the Rustfall brain itself (`Contents/Resources/brain/rustfall` in
  the app, then `~/.freefall/bin/rustfall`, then PATH) on a free loopback
  port with `--exit-with-stdin`, and keeps one session open. A brain you
  run yourself can be set as `brain_url` in the settings file.
- Model menu: Ollama, LM Studio, vLLM or any OpenAI-compatible server, each
  with its own server address and any model name, or a cloud API (its key
  from the environment). Changing the model or address restarts the brain.
- Mode (dry run, Guide, background) and sharing (full screen, or only one
  app; background needs one shared app).
- Language: English, 中文, or the system's; the menu switches at once, and
  the brain gets it as `ui_language` with the next session.
- Push to talk: hold ⌃Space (⌃⇧Space where macOS switches input sources on
  ⌃Space, read from the user's preferences as the Swift app does; either can
  be picked in the Voice menu) and speak; letting go sends it. The
  microphone (AVAudioEngine) is resampled to PCM16 24 kHz mono in 40 ms
  chunks, sent as `audio_in` media frames, then `input.audio.end`. Audio
  said while the brain still starts waits for the session. Speech to text is
  the brain's (`--stt`, settable in the Voice menu). ⇧⌘Space opens the task
  box from any app. Hot keys use Carbon `RegisterEventHotKey`: no permission
  and the key never reaches the app in front.
- Overlay: a click-through pill near the bottom of the screen with the
  microphone meter while listening, then "Transcribing…", what the agent
  is doing, and its last reply for a few seconds. Full-screen capture leaves
  it out.
- Permissions: the menu shows which of Screen Recording, Microphone,
  Accessibility and Input Monitoring the current mode needs and whether each
  is on (read again every 2 s); picking one asks macOS or opens its System
  Settings pane. The first launch shows a guide with what is missing and why.
- API keys: saved in the login Keychain (service `ai.freefall.app`, account =
  the variable name, the same entries the Swift app uses), from Model > API
  Key… or the settings window; the brain gets only the keys the chosen model
  and speech service need, as environment variables. A key already in the
  environment wins.
- Settings window (Settings…): provider, model, server address, API key,
  speech to text, talk key, language, mode and the shared app in one form;
  Save checks every field and applies all of them or none.
- Settings: `~/Library/Application Support/Freefall/rust-app.json`.

Everything but the AppKit shell (`mac.rs`, `mac/`) is tested on any OS,
including a typed task and a spoken one (push to talk with a scripted
speech-to-text) run end to end against the real Rustfall brain
(`make e2e-rustfall`).

Packaging: `make rust-app` (`scripts/build_rust_app.sh`) builds
`build/rust-app/Freefall Rust.app` with the Rustfall brain and ONNX Runtime
inside (the same staging, signing and leak check as the Swift DMG,
`scripts/dmg_brain.py`), and `make rust-app-dmg` a DMG next to it. The
preview variant is named "Freefall Rust" (`ai.freefall.rust-app`), so it
installs next to the Swift app; `--variant main` takes the Swift app's name
and identifier. Signing and notarization use the DMG's variables
(`FREEFALL_SIGN_ID`, `FREEFALL_NOTARY_*`). CI builds the debug bundle on
macOS. Not yet in the Rust app (M6d): history, app notes, updates, Live,
speech-model install, the ChatGPT plan.

The AppImage bundles the Rustfall brain (`usr/bin/rustfall`, one native
binary; no Python). The script remaps build paths in both binaries
(`--remap-path-prefix`) and fails if the home or repo path appears anywhere
in the AppDir. The brain links the system OpenSSL 3 (libssl.so.3).

Dependencies are pinned exactly in `Cargo.toml` and fixed with checksums in
`Cargo.lock`; build with `--locked`. Add one only pinned, with a reason.
Linux: `x11rb` 0.13.2, `zbus` 5.13.2 (pure Rust), `jpeg-encoder` 0.6.1 (pure
Rust, all OSes), `pipewire` 0.9.2 (optional, needs libpipewire-0.3 and clang).
