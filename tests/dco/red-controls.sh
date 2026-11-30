#!/usr/bin/env bash
# Red controls for .github/scripts/dco-check.py. Each case feeds commits in the GitHub API shape
# and requires the exit code the check must give: 0 = all signed off, 1 = a commit lacks a
# sign-off, 2 = no usable input. A control that gets any other code is red here.
set -uo pipefail
cd "$(git rev-parse --show-toplevel)"
CHECK=.github/scripts/dco-check.py
fail=0
# c <sha> <message> [parents]: one commit as a JSON line.
c() { python3 -c 'import json,sys; print(json.dumps({"sha":sys.argv[1],"commit":{"message":sys.argv[2]},"parents":[{}]*int(sys.argv[3])}))' "$1" "$2" "${3:-1}"; }
case_() {  # <name> <want rc> <json lines>
  local name=$1 want=$2 input=$3 out rc
  out=$(printf '%s\n' "$input" | python3 "$CHECK" 2>&1); rc=$?
  if [ "$rc" = "$want" ]; then echo "  ok   $name"; else echo "  FAIL $name (rc=$rc, want $want)"; printf '%s\n' "$out" | tail -3; fail=1; fi
}
SIGNED=$'fix: a thing\n\nBody.\n\nSigned-off-by: Ada Lovelace <ada@example.com>'

case_ "signed commit passes"                0 "$(c aaa "$SIGNED")"
case_ "unsigned commit fails"               1 "$(c bbb $'fix: a thing\n\nBody only.')"
case_ "one unsigned among signed fails"     1 "$(c aaa "$SIGNED")"$'\n'"$(c bbb 'docs: no sign-off')"
case_ "sign-off with no email fails"        1 "$(c ccc $'fix: x\n\nSigned-off-by: Ada Lovelace')"
case_ "sign-off not at line start fails"    1 "$(c ddd $'fix: x\n\nPlease add Signed-off-by: Ada <ada@example.com>')"
case_ "Co-authored-by alone fails"          1 "$(c eee $'fix: x\n\nCo-authored-by: Ada <ada@example.com>')"
case_ "unsigned merge commit is skipped"    0 "$(c aaa "$SIGNED")"$'\n'"$(c fff 'Merge branch main' 2)"
case_ "bot sign-off passes"                 0 "$(c ggg $'ci: bump x\n\nSigned-off-by: dependabot[bot] <support@github.com>')"
case_ "empty input is refused"              2 ""
case_ "non-JSON input is refused"           2 "not json"

[ "$fail" = 0 ] && echo "dco red controls: all pass" || echo "dco red controls: FAILED"
exit "$fail"

