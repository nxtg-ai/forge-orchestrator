#!/usr/bin/env bash
# counts.json: the release step writes it, and a wrong number in the docs is red.
# Runs the "Write counts.json" step of release.yml as written, on this build packed like the released
# archive, then the docs check with right and wrong numbers.
# Usage: bash tests/counts/run.sh <path/to/forge> <output of cargo test -- --list>
set -uo pipefail
cd "$(git rev-parse --show-toplevel)"
FORGE=$(realpath "${1:?usage: run.sh <forge> <test list>}") LIST=$(realpath "${2:?usage: run.sh <forge> <test list>}")
S=.github/scripts/counts.py
T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
fail=0
ok()  { echo "  ok   $1"; }
bad() { echo "  FAIL $1"; fail=1; }

# --- the release step
mkdir -p "$T/repo/artifacts" "$T/repo/.github/scripts" "$T/runner"
cp $S "$T/repo/.github/scripts/"
cp "$LIST" "$T/repo/artifacts/tests.txt"
tar czf "$T/repo/artifacts/forge-linux-x86_64.tar.gz" -C "$(dirname "$FORGE")" forge
python3 -I - .github/workflows/release.yml > "$T/step.sh" <<'PY'
import sys
lines = open(sys.argv[1], encoding="utf-8").read().splitlines()
i = next(n for n, l in enumerate(lines) if l.strip() == "- name: Write counts.json")
i = next(n for n in range(i, len(lines)) if lines[n].strip() == "run: |") + 1
indent = len(lines[i]) - len(lines[i].lstrip())
while i < len(lines) and (not lines[i].strip() or lines[i].startswith(" " * indent)):
    print(lines[i][indent:]); i += 1
PY
(cd "$T/repo" && RUNNER_TEMP="$T/runner" bash -e "$T/step.sh") > "$T/step.out" 2>&1 || { bad "the release step exits 0"; cat "$T/step.out"; }
python3 -I - "$T/repo/artifacts/counts.json" "$FORGE" "$LIST" <<'PY' && ok "the release step writes counts.json" || bad "the release step writes counts.json"
import json, os, sys
c = json.load(open(sys.argv[1]))
print("   ", json.dumps(c))
tests = sum(l.rstrip().endswith(": test") for l in open(sys.argv[3]))
assert list(c) == ["schema", "product", "version", "counts"], list(c)
assert c["schema"] == "nxtg-forge-counts.v1" and c["product"] == "forge-orchestrator"
cargo = next(l.split('"')[1] for l in open("Cargo.toml") if l.startswith("version = "))
assert c["version"] == cargo, (c["version"], cargo)
assert sorted(c["counts"]) == ["binary_bytes", "mcp_tools", "tests"], c["counts"]
assert c["counts"]["binary_bytes"] == os.path.getsize(sys.argv[2])
assert c["counts"]["tests"] == tests > 100, tests
assert c["counts"]["mcp_tools"] > 0
PY
[ -e "$T/repo/artifacts/tests.txt" ] && bad "tests.txt is not published as an asset" || ok "tests.txt is not published as an asset"

# --- the docs check
check() { python3 $S --forge "$FORGE" --test-list "$LIST" --check "$@" 2>&1; }
# red <name> <file> <sed edit> <expected text>
red() {
  sed "$3" "$2" > "$T/doc.md"
  cmp -s "$2" "$T/doc.md" && { bad "$1: the edit changed nothing"; return; }
  local out rc; out=$(check "$T/doc.md"); rc=$?
  if [ "$rc" = 1 ] && grep -qF -- "$4" <<<"$out"; then ok "$1"; grep -F -- "$4" <<<"$out" | sed "s|$T/doc.md|$2|; s/^/       /"
  else bad "$1 (rc=$rc, want exit 1 with: $4)"; echo "$out"; fi
}
if out=$(check); then ok "the docs as committed: $out"; else bad "the docs as committed"; echo "$out"; fi
tools=$(python3 -c "import json,sys; print(json.load(open(sys.argv[1]))['counts']['mcp_tools'])" "$T/repo/artifacts/counts.json")
red "README states a wrong tool count" README.md "s/| MCP server | $tools tools/| MCP server | 11 tools/" "says 11 for mcp_tools; the right number is $tools"
red "README states a wrong test count" README.md '$ a Forge has 1,234 tests.' "says 1234 for tests; the right number is"
printf 'No numbers here.\n' > "$T/none.md"
if out=$(check "$T/none.md"); then bad "a check that reads nothing is red"; else ok "a check that reads nothing is red"; fi

# --- a number that cannot be measured is left out, never 0
printf '#!/bin/sh\n[ "$1" = --version ] && echo "forge 9.9.9 (stage: alpha)"\n' > "$T/forge"; chmod +x "$T/forge"
: > "$T/empty.txt"
out=$(python3 $S --forge "$T/forge" --test-list "$T/empty.txt" 2> "$T/err")
if grep -q '"counts": {}' <<<"$out" && [ "$(grep -c 'left out' "$T/err")" = 2 ]; then ok "unmeasured numbers are left out with a warning"
else bad "unmeasured numbers are left out with a warning"; echo "$out"; cat "$T/err"; fi

[ "$fail" = 0 ] && echo "counts: PASS" || echo "counts: FAIL"
exit "$fail"
