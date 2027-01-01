#!/usr/bin/env bash
# Runs the tests and writes down which lines they reach, into coverage/lcov.info in cargo's target directory, with a summary
# on the screen.
#
#   scripts/coverage.sh
#
# Needs the component llvm-tools of the Rust toolchain (rustup component add llvm-tools), or LLVM_TOOLS naming a directory
# with llvm-cov and llvm-profdata of the same version.
#
# Left out is what is no part of the engine: the tests, the simulated studio they play in, other libraries, and what bindgen
# wrote.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

readonly OUT="${CARGO_TARGET_DIR:-$PWD/target}/coverage"
readonly TOOLS="${LLVM_TOOLS:-$(rustc --print target-libdir)/../bin}"
readonly LEFT_OUT='/(tests|studio|registry|library)/|/(studio|build|bindings)\.rs$'
[ -x "$TOOLS/llvm-cov" ] || { echo "there is no llvm-cov in $TOOLS: rustup component add llvm-tools" >&2; exit 1; }

export CARGO_TARGET_DIR="$OUT/target" RUSTFLAGS="-C instrument-coverage" LLVM_PROFILE_FILE="$OUT/profiles/%p-%m.profraw"
rm -rf "$OUT/profiles"

# The programs the tests are in, and those they start, as cargo names them.
programs="$(cargo test --workspace --no-run --quiet --message-format=json | python3 -c '
import json, sys
for message in map(json.loads, sys.stdin):
    if message["reason"] == "compiler-artifact" and message["executable"]:
        print("--object", message["executable"], sep="\n")')"
mapfile -t programs <<< "$programs"
cargo test --workspace --quiet

"$TOOLS/llvm-profdata" merge --sparse "$OUT"/profiles/*.profraw --output "$OUT/tests.profdata"
report=("--instr-profile=$OUT/tests.profdata" "--ignore-filename-regex=$LEFT_OUT" "${programs[@]}")
"$TOOLS/llvm-cov" report "${report[@]}"
"$TOOLS/llvm-cov" export --format=lcov "${report[@]}" > "$OUT/lcov.info"
