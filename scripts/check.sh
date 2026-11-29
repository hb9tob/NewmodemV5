#!/usr/bin/env sh
# CI gate: formatting, lints, tests, and the no-legacy-remnants rule
# (CLAUDE.md rules 1 and 8). Run from anywhere inside the repository.
set -eu

cd "$(git rev-parse --show-toplevel)"

echo "== cargo fmt --check"
cargo fmt --all -- --check

echo "== cargo clippy -D warnings"
cargo clippy --workspace --all-targets -- -D warnings

echo "== cargo test"
cargo test --workspace

echo "== forbidden legacy terms"
# CLAUDE.md and the spec name these terms in order to forbid them; the dev
# changelog records what was removed.
pattern='preamble_family|turbo|marker|header_v|rx_v2|v3_|fmt_version *[<=] *4|TURBO_GATED|legacy'
if git grep -niE "$pattern" -- . ':!CLAUDE.md' ':!docs/V5_FRAME_SPEC.md' ':!docs/CHANGELOG-dev.md' ':!scripts/check.sh'; then
    echo "error: forbidden legacy terms found (see above)" >&2
    exit 1
fi

echo "== all checks passed"
