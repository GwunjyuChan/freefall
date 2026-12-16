#!/bin/sh
# Rustfall standing in for the Python fake brain in the client tests:
#
#   FREEFALL_PYTHON=rustfall/scripts/fake_brain.sh RUSTFALL_BIN=rustfall/target/debug/rustfall \
#     cargo test --locked --manifest-path clients/Cargo.toml -p freefall-client-core --test brain_e2e
#
# The tests run `$FREEFALL_PYTHON clients/scripts/fake_brain.py [--provider P] --data-dir D`;
# this reads the same arguments and serves `rustfall serve` with the scripted
# model and decider. It prints `PORT n` and exits when stdin closes.
set -eu
provider=fake:demo
shift # clients/scripts/fake_brain.py
while [ $# -gt 0 ]; do
	case "$1" in
	--provider)
		provider=$2
		shift 2
		;;
	--data-dir) shift 2 ;; # Rustfall keeps the task store in memory
	*) shift ;;
	esac
done
exec "${RUSTFALL_BIN:?set RUSTFALL_BIN to the rustfall binary}" serve --port 0 --provider "$provider" \
	--decider fake --stt fake:search --exit-with-stdin
