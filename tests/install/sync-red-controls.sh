#!/usr/bin/env bash
# Red controls for tests/install/sync.sh: each broken copy of the check must fail the named case.
# Usage: bash tests/install/sync-red-controls.sh
set -uo pipefail
cd "$(git rev-parse --show-toplevel)"
src=.github/scripts/check-install-sync.sh
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
fail=0
# control <name> <case that must fail> <sed expression>
control() {
  sed "$3" "$src" > "$tmp/check.sh"
  if cmp -s "$src" "$tmp/check.sh"; then echo "FAIL $1: the edit changed nothing"; fail=1; return; fi
  if bash tests/install/sync.sh "$tmp/check.sh" > "$tmp/out" 2>&1; then echo "FAIL $1: the test passed"; fail=1
  elif ! grep -qF "FAIL $2:" "$tmp/out"; then echo "FAIL $1: \"$2\" did not fail"; cat "$tmp/out"; fail=1
  else echo "  ok $1 -> $2"; fi
}
control "no grace, as before #129" "lag 50 minutes after a release" 's/GRACE_HOURS:-12/GRACE_HOURS:-0/'
control "grace never ends" "drift that lasts past 12 hours" 's/GRACE_HOURS:-12/GRACE_HOURS:-99999/'
control "clock restarts at each release" "lasting drift, then another release" 's/%ct "\$replaced_by"/%ct HEAD/'
control "unknown bytes pass" "bytes main never had, right after a release" '$ s/exit 1/exit 0/'
control "the released file is not read" "the site forwards to a release that main does not pin yet" 's/ && cmp -s .*; then/ \&\& false; then/'
control "any bytes pass once a release has the file" "bytes of no release and not of main" 's/ && cmp -s .*; then/; then/'
[ "$fail" = 0 ] && echo "install sync red controls: PASS" || echo "install sync red controls: FAIL"
exit "$fail"
