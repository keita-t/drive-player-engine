#!/usr/bin/env bash
# Everything that has to hold before a change is done.
#
#   scripts/check.sh              all of it
#   scripts/check.sh PART...      parts of it: format, lint, test, model, scripts, docs
#
# model tries every interleaving of the threads that share the tape (crates/engine/src/tape.rs), with a model checker.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

format() { cargo fmt --all --check; }
lint() { cargo clippy --workspace --all-targets --quiet -- --deny warnings; }
tests() { cargo test --workspace --quiet; }
model() {
    RUSTFLAGS="--cfg loom" CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-target}/loom" cargo test --package drive-player-engine --lib --quiet model
}
scripts() { python3 scripts/test_agent_settings.py; }
docs() { python3 scripts/check_docs.py && git diff --check; }

[ $# -gt 0 ] || set -- format lint test model scripts docs
for part in "$@"; do
    echo "== $part"
    case "$part" in
        test) tests ;;
        format | lint | model | scripts | docs) "$part" ;;
        *) echo "there is no part $part" >&2; exit 2 ;;
    esac
done
