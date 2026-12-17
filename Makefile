# Freefall: one-word entry points. Everything stays inside this folder (.venv, app/build).
PY := .venv/bin/python
CLI := $(PY) -m freefall.cli

.PHONY: app app-debug app-stable brain-only open brain doctor demo dmg dmg-check rust-app rust-app-dmg test test-python test-swift clean help

help:
	@echo "make app         Python brain + Freefall.app in one go (scripts/install.sh)"
	@echo "make app-debug   same, with a faster debug build of the app"
	@echo "make app-stable  same, signed with a local identity so rebuilds keep macOS permissions"
	@echo "make open        open app/build/Freefall.app"
	@echo "make doctor      check permissions, keys and models, with fixes in plain words"
	@echo "make demo        safe dry run in the terminal with the scripted demo model (no key)"
	@echo "make brain       run the brain on ws://127.0.0.1:8765 (the app starts one by itself)"
	@echo "make dmg         dist/Freefall.dmg with the brain inside (scripts/build_dmg.sh)"
	@echo "make dmg-check   mount it and prove the app runs its bundled brain (scripts/check_dmg.sh)"
	@echo "make bench-speed end of speech to feedback, first action and written answer, offline (scripts/bench_speed.py)"
	@echo "make test        Python tests and Swift tests"
	@echo "make test-all    brain, macOS, Windows and Linux clients, protocol (clients/MONOREPO.md)"
	@echo "make check-windows  type-check the real Windows backends from any OS (rustup target add x86_64-pc-windows-msvc)"
	@echo "make check-linux type-check the Linux client for x86_64 Linux from any OS (rustup target)"
	@echo "make rust-app     the Rust macOS app as build/rust-app/Freefall Rust.app (rust-app-dmg: also a DMG)"
	@echo "make test-rustfall  Rustfall, the brain in Rust (rustfall/README.md)"
	@echo "make e2e-rustfall   the client end-to-end tests with Rustfall as their brain"
	@echo "make ci          the merge gate: lint, schema, tests with coverage, Rust, Swift, security (what CI runs)"
	@echo "make fmt         format Python (ruff) and Rust (cargo fmt), and apply safe lint fixes"
	@echo "make clean       remove .venv and build output"

app:
	scripts/install.sh

app-debug:
	scripts/install.sh --debug

app-stable:
	FREEFALL_LOCAL_SIGN=1 scripts/install.sh

brain-only:
	scripts/install.sh --brain

open:
	open app/build/Freefall.app

$(PY):
	scripts/install.sh --brain

brain: $(PY)
	$(CLI) serve

doctor: $(PY)
	$(CLI) doctor

demo: $(PY)
	$(CLI) run --provider fake:demo --decider local --text "show me a dry run"

dmg:
	scripts/build_dmg.sh

dmg-check:
	scripts/check_dmg.sh

rust-app:
	scripts/build_rust_app.sh

rust-app-dmg:
	scripts/build_rust_app.sh --dmg

test: test-python test-swift

test-python: $(PY)
	$(PY) -m pip install --quiet --disable-pip-version-check -e '.[dev]' 2>/dev/null || uv pip install --quiet --python $(PY) -e '.[dev]'
	$(PY) -m pytest -p no:cacheprovider

test-swift:
	app/scripts/test.sh

clean:
	rm -rf .venv app/build app/.build build/dmg dist

# ---------------------------------------------------------------- monorepo parts (clients/MONOREPO.md)
# These targets never write the installed app's brain path: `make venv` builds
# .venv for tests only.
CLIENTS := clients/Cargo.toml

.PHONY: venv test-all test-brain test-protocol test-clients test-windows check-windows test-linux test-macos test-macos-rust check-macos build-clients check-linux e2e-linux appimage-linux

# The Windows backends type-check from any OS: `rustup target add
# x86_64-pc-windows-msvc` for the pinned toolchain first (no linker needed).
RUST_TOOLCHAIN := 1.98.1
WINDOWS_TARGET := x86_64-pc-windows-msvc
# The macOS client's real backends (clients/macos) type-check from Linux too:
# `rustup target add aarch64-apple-darwin` for the pinned toolchain (no SDK needed).
MACOS_TARGET := aarch64-apple-darwin

# The Linux client's real backends compile only for Linux. check-linux
# type-checks them for x86_64 Linux from macOS or Windows with the pinned
# toolchain from rustup (no linker, no C libraries). The pipewire feature
# needs libpipewire, so it is built on Linux only (e2e-linux, appimage-linux).
RUSTUP ?= $(shell command -v rustup 2>/dev/null || echo /opt/homebrew/opt/rustup/bin/rustup)
LINUX_TARGET := x86_64-unknown-linux-gnu

venv:
	@if [ ! -x $(PY) ]; then if command -v uv >/dev/null 2>&1; then uv venv --quiet --python ">=3.11" .venv; else python3 -m venv .venv; fi; fi
	@if command -v uv >/dev/null 2>&1; then uv pip install --quiet --python $(PY) -e '.[dev]'; else $(PY) -m pip install --quiet --disable-pip-version-check -e '.[dev]'; fi

test-all: test-brain test-macos test-clients

test-brain: venv
	$(PY) -m pytest -p no:cacheprovider

test-protocol: venv
	$(PY) -m pytest -p no:cacheprovider tests/test_protocol_spec.py
	app/scripts/test.sh --filter ProtocolSpecTests
	cargo test --locked --manifest-path $(CLIENTS) -p freefall-client-core --test spec

test-clients: venv
	FREEFALL_PYTHON=$(abspath $(PY)) cargo test --locked --manifest-path $(CLIENTS)

test-windows:
	cargo test --locked --manifest-path $(CLIENTS) -p freefall-windows

# The toolchain's own cargo and rustc, so a Homebrew Rust earlier on PATH is not used.
check-windows:
	RUSTFLAGS="-D warnings" RUSTC="$$(rustup which --toolchain $(RUST_TOOLCHAIN) rustc)" \
		"$$(rustup which --toolchain $(RUST_TOOLCHAIN) cargo)" check --locked --manifest-path $(CLIENTS) \
		--workspace --all-targets --target $(WINDOWS_TARGET)

test-linux:
	cargo test --locked --manifest-path $(CLIENTS) -p freefall-linux

check-linux:
	$(RUSTUP) toolchain install $(RUST_TOOLCHAIN) --profile minimal --target $(LINUX_TARGET) --no-self-update
	RUSTC="$$($(RUSTUP) which rustc --toolchain $(RUST_TOOLCHAIN))" CARGO_TARGET_DIR=clients/target/linux-check \
		"$$($(RUSTUP) which cargo --toolchain $(RUST_TOOLCHAIN))" check --locked --manifest-path $(CLIENTS) \
		-p freefall-linux -p freefall-client-core --target $(LINUX_TARGET) --tests

# Linux only: Xvfb, at-spi2-core and the GTK fixture (clients/linux/scripts/e2e.sh).
e2e-linux: venv
	FREEFALL_PYTHON=$(abspath $(PY)) clients/linux/scripts/e2e.sh

# Linux x86_64 only: builds .scratch/appimage/Freefall-x86_64.AppImage. Never publishes.
appimage-linux:
	clients/linux/packaging/build-appimage.sh

test-macos:
	app/scripts/test.sh

# The macOS client in Rust (clients/macos): pure rules on any OS; check-macos
# type-checks and lints its real backends for Apple silicon from any OS.
test-macos-rust:
	cargo test --locked --manifest-path $(CLIENTS) -p freefall-macos -p freefall-mac-app

check-macos:
	$(CARGO) clippy --locked --manifest-path $(CLIENTS) -p freefall-macos -p freefall-mac-app --all-targets --target $(MACOS_TARGET) -- -D warnings

build-clients:
	cargo build --locked --release --manifest-path $(CLIENTS)

# Rustfall: the brain in Rust (rustfall/README.md). Every test runs offline.
RUSTFALL := rustfall/Cargo.toml
.PHONY: test-rustfall e2e-rustfall build-rustfall rustfall-fixtures

test-rustfall:
	cargo test --locked --manifest-path $(RUSTFALL)

# The client end-to-end tests with Rustfall as their brain instead of Python.
e2e-rustfall:
	cargo build --locked --manifest-path $(RUSTFALL) -p rustfall
	RUSTFALL_BIN=$(abspath rustfall/target/debug/rustfall) FREEFALL_PYTHON=$(abspath rustfall/scripts/fake_brain.sh) \
		cargo test --locked --manifest-path $(CLIENTS) -p freefall-client-core --test brain_e2e
	RUSTFALL_BIN=$(abspath rustfall/target/debug/rustfall) \
		cargo test --locked --manifest-path $(CLIENTS) -p freefall-mac-app end_to_end

build-rustfall:
	cargo build --locked --release --manifest-path $(RUSTFALL)

# Rewrite the parity fixtures and generated rules from the Python brain (after
# editing brain/prompt.py, commands.py, draw.py, act/keys.py, open_links.py,
# elements.py, instant.py, safety/gate.py, decide/ or redact.py). The Unicode tables
# (gen_unicode_tables.py) change only with a Python upgrade.
RUSTFALL_GENERATED := rustfall/crates/rustfall-brain/tests/fixtures rustfall/crates/rustfall-point/tests/fixtures \
	rustfall/crates/rustfall-voice/tests/fixtures rustfall/crates/rustfall-mcp/tests/fixtures \
	rustfall/crates/rustfall-mcp/src/tools.json rustfall/crates/rustfall-live/tests/fixtures \
	rustfall/crates/rustfall-update/tests/fixtures rustfall/crates/rustfall-voice/src/speech_models.json \
	rustfall/crates/rustfall-voice/src/speech_fbanks.json rustfall/crates/rustfall-llm/tests/fixtures \
	rustfall/crates/rustfall-brain/src/safety/rules.rs rustfall/crates/rustfall-llm/src/redact_rules.rs \
	rustfall/crates/rustfall/tests/fixtures
rustfall-fixtures: venv
	$(PY) rustfall/scripts/gen_prompt_fixtures.py
	$(PY) rustfall/scripts/gen_command_fixtures.py
	$(PY) rustfall/scripts/gen_safety_rules.py
	$(PY) rustfall/scripts/gen_safety_fixtures.py
	$(PY) rustfall/scripts/gen_decider_fixtures.py
	$(PY) rustfall/scripts/gen_act_fixtures.py
	$(PY) rustfall/scripts/gen_element_fixtures.py
	$(PY) rustfall/scripts/gen_instant_fixtures.py
	$(PY) rustfall/scripts/gen_routine_fixtures.py
	$(PY) rustfall/scripts/gen_point_fixtures.py
	$(PY) rustfall/scripts/gen_voice_fixtures.py
	$(PY) rustfall/scripts/gen_app_notes_fixtures.py
	$(PY) rustfall/scripts/gen_mcp_fixtures.py
	$(PY) rustfall/scripts/gen_live_fixtures.py
	$(PY) rustfall/scripts/gen_realtime_fixtures.py
	$(PY) rustfall/scripts/gen_update_fixtures.py
	$(PY) rustfall/scripts/gen_speech_models.py
	$(PY) rustfall/scripts/gen_speech_fixtures.py
	$(PY) rustfall/scripts/gen_catalog_fixtures.py
	$(PY) rustfall/scripts/gen_computer_use_fixtures.py
	$(PY) rustfall/scripts/gen_realtime_planner_fixtures.py
	$(PY) rustfall/scripts/gen_replay_fixtures.py

# ---------------------------------------------------------------- CI gate (CONTRIBUTING.md: The merge gate)
# `make ci` runs what CI runs, in this order, and stops at the first problem.
# Each CI job runs one of the ci-* targets below (Windows jobs run the same
# pytest and cargo commands directly, since this Makefile uses .venv/bin).
# Tools are pinned and checksum-verified into .tools/ by scripts/ci/tools.sh;
# Rust comes from rustup's pinned toolchain, never a Homebrew cargo on PATH.
TOOLS_BIN := .tools/bin
TPY := .tools/venv/bin
# The pinned toolchain's own folder first on PATH, so cargo, rustc, clippy and
# rustfmt all come from it (a Homebrew Rust on PATH has no Windows std).
TOOLCHAIN_BIN = $(dir $(shell rustup which --toolchain $(RUST_TOOLCHAIN) cargo))
CARGO = PATH="$(TOOLCHAIN_BIN):$$PATH" cargo
# Line coverage of the brain on macOS was 81.11% on 15 Dec 2026; the floor
# sits one point under it. Raise it when coverage goes up, never lower it.
# Linux and Windows skip the macOS-only modules, so they report coverage
# without a floor.
COV_FLOOR := 80.11
ifeq ($(shell uname -s),Darwin)
COV_FAIL_UNDER := $(COV_FLOOR)
else
COV_FAIL_UNDER := 0
endif
# Own temp folder: the shared system one is cleaned up by other pytest runs on
# the same machine, which fails tests at setup.
PYTEST_ARGS := -p no:cacheprovider --basetemp .scratch/pytest-tmp
# The public tree's leak scan; the dev repo runs the export check instead (end of file).
LEAK_SCAN = $(TPY)/python scripts/ci/gate.py leaks

.PHONY: ci tools fmt ci-lint ci-types ci-schema ci-python ci-rust ci-swift ci-swift-lint ci-security ci-secrets ci-deps ci-workflows ci-leaks ci-conflicts

ci: ci-lint ci-schema ci-python ci-rust ci-swift ci-security
	@echo "make ci: PASS"

tools:
	@scripts/ci/tools.sh

fmt: tools
	$(TPY)/ruff check --fix .
	$(TPY)/ruff format .
	$(CARGO) fmt --manifest-path $(CLIENTS) --all
	$(CARGO) fmt --manifest-path $(RUSTFALL) --all

# Lint: ruff (rules in pyproject.toml), ruff format, cargo fmt; mypy reports only.
ci-lint: tools venv
	$(TPY)/ruff check .
	$(TPY)/ruff format --check .
	$(CARGO) fmt --manifest-path $(CLIENTS) --all --check
	$(CARGO) fmt --manifest-path $(RUSTFALL) --all --check
	@$(MAKE) --no-print-directory ci-types

ci-types: tools venv
	@n=$$($(TPY)/mypy --python-executable $(PY) 2>&1 | grep -c ': error:' || true); \
		echo "mypy (report only, not a gate yet): $$n error(s) in src/"

# The protocol schema is valid JSON Schema and every example in it validates,
# and the brain's frames match it (tests/test_protocol_spec.py).
ci-schema: venv
	$(PY) -m pytest $(PYTEST_ARGS) tests/test_protocol_spec.py

ci-python: venv
	@mkdir -p .scratch/coverage
	$(PY) -m coverage run -m pytest $(PYTEST_ARGS)
	@echo "line coverage (%), floor $(COV_FAIL_UNDER):"
	$(PY) -m coverage report --format=total --fail-under=$(COV_FAIL_UNDER)

# Clippy with warnings as errors (also for the Windows backends from macOS and
# Linux), then every client test, end to end against the real brain.
ci-rust: venv
	$(CARGO) clippy --locked --manifest-path $(CLIENTS) --workspace --all-targets -- -D warnings
	@if ! rustup target list --toolchain $(RUST_TOOLCHAIN) --installed | grep -qx $(WINDOWS_TARGET); then \
		echo "missing: rustup target add $(WINDOWS_TARGET) --toolchain $(RUST_TOOLCHAIN)"; exit 1; fi
	$(CARGO) clippy --locked --manifest-path $(CLIENTS) --workspace --all-targets --target $(WINDOWS_TARGET) -- -D warnings
	@if ! rustup target list --toolchain $(RUST_TOOLCHAIN) --installed | grep -qx $(MACOS_TARGET); then \
		echo "missing: rustup target add $(MACOS_TARGET) --toolchain $(RUST_TOOLCHAIN)"; exit 1; fi
	$(MAKE) --no-print-directory check-macos
	FREEFALL_PYTHON=$(abspath $(PY)) $(CARGO) test --locked --manifest-path $(CLIENTS)
	$(CARGO) clippy --locked --manifest-path $(RUSTFALL) --workspace --all-targets -- -D warnings
	$(CARGO) test --locked --manifest-path $(RUSTFALL)
	$(CARGO) build --locked --manifest-path $(RUSTFALL) -p rustfall
	RUSTFALL_BIN=$(abspath rustfall/target/debug/rustfall) FREEFALL_PYTHON=$(abspath rustfall/scripts/fake_brain.sh) \
		$(CARGO) test --locked --manifest-path $(CLIENTS) -p freefall-client-core --test brain_e2e
	RUSTFALL_BIN=$(abspath rustfall/target/debug/rustfall) \
		$(CARGO) test --locked --manifest-path $(CLIENTS) -p freefall-mac-app end_to_end
	$(PY) rustfall/scripts/gen_prompt_fixtures.py
	$(PY) rustfall/scripts/gen_command_fixtures.py
	$(PY) rustfall/scripts/gen_safety_rules.py
	$(PY) rustfall/scripts/gen_safety_fixtures.py
	$(PY) rustfall/scripts/gen_decider_fixtures.py
	$(PY) rustfall/scripts/gen_act_fixtures.py
	$(PY) rustfall/scripts/gen_element_fixtures.py
	$(PY) rustfall/scripts/gen_instant_fixtures.py
	$(PY) rustfall/scripts/gen_routine_fixtures.py
	$(PY) rustfall/scripts/gen_point_fixtures.py
	$(PY) rustfall/scripts/gen_voice_fixtures.py
	$(PY) rustfall/scripts/gen_app_notes_fixtures.py
	$(PY) rustfall/scripts/gen_mcp_fixtures.py
	$(PY) rustfall/scripts/gen_live_fixtures.py
	$(PY) rustfall/scripts/gen_realtime_fixtures.py
	$(PY) rustfall/scripts/gen_update_fixtures.py
	$(PY) rustfall/scripts/gen_speech_models.py
	$(PY) rustfall/scripts/gen_speech_fixtures.py
	$(PY) rustfall/scripts/gen_catalog_fixtures.py
	$(PY) rustfall/scripts/gen_computer_use_fixtures.py
	$(PY) rustfall/scripts/gen_realtime_planner_fixtures.py
	$(PY) rustfall/scripts/gen_replay_fixtures.py
	git diff --exit-code $(RUSTFALL_GENERATED) || \
		(echo "Rustfall parity fixtures are out of date: run make rustfall-fixtures"; exit 1)

# A bare @State attribute fails to build with the macOS 27 SDK under Command
# Line Tools (it is a macro there whose plugin ships only with Xcode, #386).
# Views use @ViewState (app/Sources/*/ViewState.swift) instead. Catches
# @State, @SwiftUI.State and @State<...>; comment lines are skipped.
ci-swift-lint:
	@if grep -rnE '@(SwiftUI\.)?State([^A-Za-z0-9_]|$$)' app/Sources app/Tests | grep -vE '^[^:]+:[0-9]+:[[:space:]]*//'; then \
		echo "bare @State found: use @ViewState instead (#386)"; exit 1; fi

ci-swift: ci-swift-lint
	@if [ "$$(uname -s)" = Darwin ]; then \
		swift build --package-path app && app/scripts/test.sh; \
	else echo "swift: macOS only, skipped on $$(uname -s)"; fi

ci-security: ci-secrets ci-deps ci-workflows ci-leaks ci-conflicts

# Secrets anywhere in the git history (.gitleaksignore lists the one reviewed false positive).
ci-secrets: tools
	$(TOOLS_BIN)/gitleaks detect --source . --no-banner --redact --exit-code 1

# Known vulnerabilities: every exact Python pin (pyproject.toml, all platforms
# and extras), the DMG's hashed brain lock, the CI tools' lock; then RustSec
# advisories, licenses and sources (crates.io only) with cargo-deny.
ci-deps: tools
	$(TPY)/python scripts/ci/gate.py pins --out .scratch/ci/pins.txt
	$(TPY)/pip-audit --strict --progress-spinner off --no-deps --disable-pip -r .scratch/ci/pins.txt
	@if [ -f scripts/brain-lock.txt ]; then \
		$(TPY)/pip-audit --strict --progress-spinner off --require-hashes --disable-pip -r scripts/brain-lock.txt; fi
	$(TPY)/pip-audit --strict --progress-spinner off --require-hashes --disable-pip -r scripts/ci/requirements-tools.txt
	PATH="$(TOOLCHAIN_BIN):$$PATH" $(TOOLS_BIN)/cargo-deny --manifest-path $(CLIENTS) --locked check

# Workflows: actionlint, zizmor, and our policy (no pull_request_target,
# actions pinned by commit, read-only token by default, a timeout on every
# job, no continue-on-error).
ci-workflows: tools
	$(TOOLS_BIN)/actionlint
	$(TPY)/zizmor --no-progress --min-severity low .github
	$(TPY)/python scripts/ci/gate.py workflows

ci-leaks: tools venv
	$(LEAK_SCAN)

# Merge conflict markers in any tracked text file, docs/ included (stdlib only).
ci-conflicts: venv
	$(PY) scripts/ci/gate.py conflicts

# End of speech to feedback, first action and first written answer, offline:
# fake model, fixture audio, a simulated FixtureApp, fixed seed.
# ARGS="--runs 5 --scenario search" for a quick look, ARGS="--replay" for the endpoint only.
.PHONY: bench-speed
bench-speed: venv
	$(PY) scripts/bench_speed.py $(ARGS)

