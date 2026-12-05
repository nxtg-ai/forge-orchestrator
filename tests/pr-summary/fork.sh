#!/usr/bin/env bash
# The PR Summary job (pr-protection.yml) must pass on a pull request from a fork. A fork's
# GITHUB_TOKEN is read-only, so a comment call returns 403 (#145, run 47270412140).
# This runs the step's github-script under node with a mocked client that answers every comment
# call with 403 unless the head repo is this repo, and requires, for each case:
#   - the script finishes (no 403 escapes);
#   - every job in the summary job's `needs` has a row in the job summary;
#   - a fork (or deleted fork) gets no comment call; this repo's PR creates or updates one comment.
# Usage: bash tests/pr-summary/fork.sh [workflow-file]   (default .github/workflows/pr-protection.yml)
# Exit 0 when every case passes, 1 otherwise (each failure printed as "FAIL <case>: <why>").
set -uo pipefail
cd "$(git rev-parse --show-toplevel)"
WF=${1:-.github/workflows/pr-protection.yml}
command -v node >/dev/null || { echo "FAIL node is not installed"; exit 1; }

python3 -I - "$WF" <<'PY'
import json, re, subprocess, sys, tempfile

text = open(sys.argv[1]).read()
# The summary job's needs, and the script block of its "Post summary comment" step.
job = text[text.index("\n  summary:"):]
needs = [n.strip() for n in re.search(r"needs: \[([^\]]*)\]", job).group(1).split(",")]
lines = job[job.index("name: Post summary comment"):].splitlines()
start = next(i for i, l in enumerate(lines) if l.strip() == "script: |") + 1
indent = len(lines[start]) - len(lines[start].lstrip())
body = []
for l in lines[start:]:
    if l.strip() and len(l) - len(l.lstrip()) < indent:
        break
    body.append(l[indent:])
script = "\n".join(body).replace(
    "${{ toJSON(needs) }}", json.dumps({n: {"result": "success"} for n in needs}))

OURS = "nxtg-ai/forge-orchestrator"
cases = [  # name, head repo full_name (None = deleted fork), comment already there, expected calls
    ("fork PR", "someone/forge-orchestrator", False, []),
    ("deleted fork", None, False, []),
    ("own PR, first run", OURS, False, ["create"]),
    ("own PR, re-run", OURS, True, ["update"]),
]
fail = 0
for name, head, existing, want in cases:
    js = """
const head = %(head)s, ro = head !== %(ours)s;
const calls = []; let summary = '';
const deny = op => { calls.push(op); if (ro) { const e = new Error('Resource not accessible by integration'); e.status = 403; throw e; } };
const github = { rest: { issues: {
  listComments: async () => ({ data: %(existing)s ? [{ id: 7, body: '## PR Protection Summary (old)' }] : [] }),
  createComment: async () => deny('create'), updateComment: async () => deny('update') } } };
const core = { summary: { addRaw(b) { summary += b; return this; }, async write() {} }, notice() {} };
const context = { repo: { owner: 'nxtg-ai', repo: 'forge-orchestrator' }, issue: { number: 1 },
  payload: { pull_request: { head: { repo: head === null ? null : { full_name: head } } } } };
(async () => { %(script)s })().then(
  () => console.log(JSON.stringify({ ok: true, calls, summary })),
  e => console.log(JSON.stringify({ ok: false, err: `${e.status} ${e.message}`, calls, summary })));
""" % {"head": json.dumps(head), "ours": json.dumps(OURS), "existing": json.dumps(existing), "script": script}
    with tempfile.NamedTemporaryFile("w", suffix=".js", delete=False) as f:
        f.write(js)
    out = subprocess.run(["node", f.name], capture_output=True, text=True)
    try:
        r = json.loads(out.stdout.strip().splitlines()[-1])
    except (ValueError, IndexError):
        print(f"  FAIL {name}: node printed no result: {out.stderr.strip()[:200]}"); fail = 1; continue
    why = []
    if not r["ok"]:
        why.append(f"the script failed: {r['err']}")
    missing = [n for n in needs if f"| {n} |" not in r["summary"]]
    if missing:
        why.append(f"job summary lacks {', '.join(missing)}")
    if r["calls"] != want:
        why.append(f"comment calls {r['calls']}, want {want}")
    if why:
        print(f"  FAIL {name}: " + "; ".join(why)); fail = 1
    else:
        print(f"  ok   {name}")
print(f"pr-summary fork check: {'FAILED' if fail else 'all pass'} ({len(needs)} gates: {', '.join(needs)})")
sys.exit(fail)
PY
