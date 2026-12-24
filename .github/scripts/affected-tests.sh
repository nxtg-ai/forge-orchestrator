#!/usr/bin/env bash
# Before a push: format, lint, and the tests that the change on this branch can break.
#
#   .github/scripts/affected-tests.sh           run them
#   .github/scripts/affected-tests.sh --print   only show which tests it would run
#
# CI runs every test on every PR. This is the short local check before it. A file this script does
# not know runs every test, and so does a change to code that everything uses (`core`, `brain`).
# It compares the checked-out commit with origin/main, so push the branch that is checked out.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

base=$(git merge-base origin/main HEAD 2>/dev/null) || base=
all=
units=()   # name filters for the unit tests
suites=()  # files in tests/

while IFS= read -r file; do
  case $file in
    src/pod/* | src/cli/pod.rs | scripts/*) units+=(pod::) suites+=(pod_adopt pod_parity names) ;;
    src/mcp/* | src/cli/mcp.rs) units+=(mcp::) suites+=(mcp_integration mcp_project_binding names env_file) ;;
    src/tui/*) units+=(tui:: cli::) ;;
    src/detect/*) units+=(detect:: cli::) suites+=(integration doctor_integration) ;;
    src/adapters/*) units+=(adapters:: fleet:: tui:: cli::) suites+=(integration names home_guard env_file) ;;
    tests/common/* | tests/fixtures/* | tests/examples/*) all="$file" ;;
    tests/*/*) ;; # scripts that only CI runs
    tests/*.rs) name=${file#tests/}; [ -e "$file" ] && suites+=("${name%.rs}") ;;
    STAGE) units+=(mcp::) ;;
    *.md | docs/* | assets/* | .github/* | install.sh | server.json | LICENSE | NOTICE) ;;
    *) all="$file" ;;
  esac
done < <(if [ -n "$base" ]; then git diff --name-only --no-renames "$base" HEAD; else echo "no origin/main"; fi)

runs=()
if [ -n "$all" ]; then
  echo "every test, because of: $all"
  runs+=("cargo test --locked")
else
  # The unit tests are in the library and in the binary, so no --lib here.
  [ ${#units[@]} -eq 0 ] || runs+=("cargo test --locked --lib --bins -- $(printf '%s\n' "${units[@]}" | sort -u | paste -sd' ')")
  [ ${#suites[@]} -eq 0 ] || runs+=("cargo test --locked $(printf -- '--test %s\n' "${suites[@]}" | sort -u | paste -sd' ')")
  # Then no Rust changed, and there is nothing to lint either.
  [ ${#runs[@]} -gt 0 ] || { echo "no cargo test covers the files that changed"; exit 0; }
fi
printf '%s\n' "${runs[@]}"
[ "${1:-}" != --print ] || exit 0

cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
for run in "${runs[@]}"; do $run; done
