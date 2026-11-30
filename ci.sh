#!/usr/bin/env bash
# CI for osm-update. Same checks everywhere: the pre-commit hook runs this
# before every commit (a failure blocks the commit), and GitHub Actions runs
# it on every push once the repo is on GitHub.
#   ./ci.sh          run it by hand
set -uo pipefail
cd "$(dirname "$0")"

fail() {
  echo
  echo "CI FAILED at: $1"
  echo "  fix: $2"
  exit 1
}
step() { printf '\n== %s\n' "$1"; }

step "1/4 format"
cargo fmt --check || fail "format" "run  cargo fmt  and commit again"

step "2/4 lint (clippy, warnings are errors)"
cargo clippy --all-targets --locked -q -- -D warnings || fail "lint" "fix the warnings shown above"

step "3/4 tests: unit + harsh update simulation (network drops, power loss, chaos)"
cargo test --locked -q || fail "tests" "a test above failed; INVARIANT/SPAM/CADENCE lines name the broken rule"

step "4/4 release build"
cargo build --release --locked -q || fail "release build" "see the compiler errors above"

echo
echo "CI passed"
