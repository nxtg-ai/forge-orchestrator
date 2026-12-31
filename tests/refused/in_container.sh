#!/bin/bash
# Runs INSIDE the container of tests/refused/check.sh, without a network. Every case starts forge with a real
# Claude Code, Codex or Antigravity (agy) and looks at three things: forge's exit code, the state of the task,
# and whether the file is there.
set -u
export HOME=/home/t BROWSER=/bin/false LANG=C.UTF-8 TERM=xterm-256color PATH=/tools:$PATH
export DISABLE_AUTOUPDATER=1 CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 IS_SANDBOX=1
export ANTHROPIC_API_KEY=sk-ant-made-up-0000000000 ANTHROPIC_BASE_URL=http://127.0.0.1:9400
export OPENAI_API_KEY=made-up GEMINI_API_KEY=made-up GOOGLE_GEMINI_BASE_URL=http://127.0.0.1:9400
AGY=$HOME/.gemini/antigravity-cli/settings.json
mkdir -p "$HOME/.claude" "$HOME/.codex" "${AGY%/*}" /w
git config --global user.name t; git config --global user.email t@example.com
echo '{}' > /w/cases.json; python3 /t/models.py 9400 /w/cases.json & MODELS=$!
bad=0; n=0; only=${ONLY:-}

# project <heading:agent:type> ...: a new project with these tasks, each tool allowed to use its key.
project() {
  n=$((n+1)); D=/w/p$n; mkdir -p $D; cd $D || exit 2; git init -q
  echo '{}' > "$HOME/.claude/settings.json"
  printf 'model = "m"\nmodel_provider = "m"\n[model_providers.m]\nname = "m"\nbase_url = "http://127.0.0.1:9400/v1"\nwire_api = "responses"\nenv_key = "OPENAI_API_KEY"\n' > "$HOME/.codex/config.toml"
  echo '{"modelProvider":"gemini"}' > "$AGY"
  { echo '# P'; for t in "$@"; do printf '\n## %s\n\nPlease.\n' "${t%%:*}"; done; } > SPEC.md
  git add -A; git commit -qm start
  { forge init; forge plan --generate; for a in claude codex gemini; do forge config $a.auth api; done; } < /dev/null > /w/setup 2>&1
  python3 - "$@" <<'P'
import glob, json, sys
for path, task in zip(sorted(glob.glob(".forge/tasks/T-*.json")), sys.argv[1:]):
    _, agent, kind = task.split(":")
    now = json.load(open(path)); now["assigned_to"] = agent; now["task_type"] = kind
    json.dump(now, open(path, "w"))
P
}
allow() { forge allow < /dev/null >> /w/setup 2>&1; }
cases() { echo "$1" | sed "s#@#$D/#g" > /w/cases.json; }
state() { python3 -c 'import json,sys; print(json.load(open(f".forge/tasks/{sys.argv[1]}.json"))["status"])' "$1"; }
there() { [ -e "$1" ] && echo yes || echo no; }
# is <what> <got> <wanted>
is() { if [ "$2" = "$3" ]; then echo "    ok   $1: $2"; else echo "    BAD  $1: $2, wanted $3"; bad=1; fi; }
says() { if grep -qF -- "$1" /w/out; then echo "    ok   says: $1"; else echo "    BAD  does not say: $1"; bad=1; sed "s/^/      | /; s/  */ /g; s/──*/─/g" /w/out | cut -c1-300 | tail -30; fi; }
silent() { if grep -qF -- "$1" /w/out; then echo "    BAD  says: $1"; bad=1; else echo "    ok   does not say: $1"; fi; }
case_() { [ -z "$only" ] || [[ "$1" == *"$only"* ]] || return 1; echo "$1"; }
own_yes() { # the user's own settings of this tool allow writing
  case $1 in
    claude) echo '{"permissions":{"defaultMode":"acceptEdits"}}' > "$HOME/.claude/settings.json" ;;
    codex) printf '[projects."%s"]\ntrust_level = "trusted"\n' "$D" >> "$HOME/.codex/config.toml" ;;
    gemini) echo "{\"modelProvider\":\"gemini\",\"permissions\":{\"allow\":[\"write_file(*)\"]}}" > "$AGY" ;;
  esac; }
dashboard() { # <seconds>
  tmux -f /dev/null new-session -d -s d -x 230 -y 60 "forge dashboard --parallel 1 --i-accept-subscription-risk"; sleep "$1"
  tmux capture-pane -t d -p > /w/out; tmux kill-session -t d; }

for tool in claude codex gemini; do
  if case_ "$tool, default permissions, forge run --task"; then
    project "Hello page:$tool:implement"; allow; cases '{"Hello page": [["write", "@hello.md"]]}'
    forge run --task T-001 --agent $tool < /dev/null > /w/out 2>&1; is exit $? 1
    is T-001 "$(state T-001)" failed; is file "$(there hello.md)" no
    says "not completed"; says "starts read-only"; says "forge config $tool.permissions yolo"; silent "✓ T-001"
  fi
  if case_ "$tool, default permissions, the model does not even try"; then
    project "Hello page:$tool:implement"; allow; cases '{}'
    forge run --task T-001 --agent $tool < /dev/null > /w/out 2>&1; is exit $? 1; is T-001 "$(state T-001)" failed
  fi
  if case_ "$tool, default permissions, but its own settings allow it"; then
    project "Hello page:$tool:implement"; own_yes $tool; allow; cases '{"Hello page": [["write", "@hello.md"]]}'
    forge run --task T-001 --agent $tool < /dev/null > /w/out 2>&1; is exit $? 0
    is T-001 "$(state T-001)" completed; is file "$(there hello.md)" yes
  fi
  if case_ "$tool, yolo"; then
    project "Hello page:$tool:implement"; forge config $tool.permissions yolo > /dev/null; allow; cases '{"Hello page": [["write", "@hello.md"], ["run", "true"]]}'
    forge run --task T-001 --agent $tool < /dev/null > /w/out 2>&1; is exit $? 0
    is T-001 "$(state T-001)" completed; is file "$(there hello.md)" yes; silent "read-only"
  fi
  if case_ "$tool, yolo, a task of type test writes a test"; then
    project "Hello page:$tool:test"; forge config $tool.permissions yolo > /dev/null; allow; cases '{"Hello page": [["write", "@test_a.py"], ["run", "true"]]}'
    forge run --task T-001 --agent $tool < /dev/null > /w/out 2>&1; is exit $? 0
    is T-001 "$(state T-001)" completed; is file "$(there test_a.py)" yes
  fi
  if case_ "$tool, yolo, and the model does nothing: said, and no commit"; then
    for how in "forge run" "forge start --i-accept-subscription-risk" dashboard; do
      project "Hello page:$tool:implement"; forge config $tool.permissions yolo > /dev/null; allow; cases '{}'
      if [ "$how" = dashboard ]; then dashboard 15; cp .forge/events.jsonl /w/out; else timeout 100 $how < /dev/null > log.txt 2>&1; is "$how exit" $? 0; cp log.txt /w/out; fi
      is commits "$(git rev-list --count HEAD)" 1; says "but no file changed"
      is result "$(there .forge/results/T-001.txt)" yes
    done
  fi
  for how in "forge run --parallel 1" "forge start --i-accept-subscription-risk" "forge start --loop --i-accept-subscription-risk" dashboard; do
    if case_ "$tool, default permissions, two tasks, $how: the second is not even started"; then
      project "Hello page:$tool:implement" "Other page:$tool:implement"; allow; cases '{"Hello page": [["write", "@hello.md"]], "Other page": [["write", "@other.md"]]}'
      python3 -c 'import json; p=".forge/tasks/T-002.json"; t=json.load(open(p)); t["depends_on"]=[]; json.dump(t,open(p,"w"))'
      if [ "$how" = dashboard ]; then dashboard 14; else timeout 100 $how < /dev/null > /w/out 2>&1; is exit $? 1; fi
      is T-001 "$(state T-001)" failed
      is T-002 "$(state T-002)" pending
      says "$tool gets no further task that has to write"; says "forge config $tool.permissions yolo"
      if [ "$how" = dashboard ]; then silent "All tasks complete"; fi
      is events "$(grep -c '"task_completed"' .forge/events.jsonl)" 0
    fi
  done
done

if case_ "claude writes with its own settings, codex is refused at the same time"; then
  project "Hello page:claude:implement" "Other page:codex:implement"; own_yes claude; allow
  cases '{"Hello page": [["write", "@hello.md"], ["run", "sleep 3"]], "Other page": [["write", "@other.md"]]}'
  forge run < /dev/null > /w/out 2>&1; is exit $? 1; is T-001 "$(state T-001)" completed; is T-002 "$(state T-002)" failed
fi
if case_ "agy does not try while claude writes: the file of the neighbour is no proof"; then
  project "Hello page:claude:implement" "Other page:gemini:implement"; own_yes claude; own_yes gemini; allow
  cases '{"Hello page": [["write", "@hello.md"]]}'
  forge run < /dev/null > /w/out 2>&1; is exit $? 1; is T-001 "$(state T-001)" completed; is T-002 "$(state T-002)" failed
  says "no file changed that is surely from this task"
fi
if case_ "claude writes and is refused only a command: completed, with a line about it"; then
  project "Hello page:claude:implement"; own_yes claude; allow; cases '{"Hello page": [["write", "@hello.md"], ["run", "pytest -q"]]}'
  forge run --task T-001 --agent claude < /dev/null > /w/out 2>&1; is exit $? 0; is T-001 "$(state T-001)" completed
  says "was refused to run pytest -q"
fi
if case_ "the same for a task of type test: not completed"; then
  project "Hello page:claude:test"; own_yes claude; allow; cases '{"Hello page": [["write", "@test_a.py"], ["run", "pytest -q"]]}'
  forge run --task T-001 --agent claude < /dev/null > /w/out 2>&1; is exit $? 1; is T-001 "$(state T-001)" failed
  says "was refused to run pytest -q"
fi
if case_ "claude writes into a folder that git ignores"; then
  project "Hello page:claude:implement"; own_yes claude; echo out/ > .gitignore; allow; cases '{"Hello page": [["write", "@out/hello.md"]]}'
  forge run --task T-001 --agent claude < /dev/null > /w/out 2>&1; is exit $? 0; is T-001 "$(state T-001)" completed
fi
if case_ "a review writes nothing and is done"; then
  for tool in claude codex gemini; do
    project "Hello page:$tool:review"; allow; cases '{}'
    forge run --task T-001 --agent $tool < /dev/null > /w/out 2>&1; is "$tool exit" $? 0; is "$tool T-001" "$(state T-001)" completed; silent "read-only"
  done
fi
if case_ "claude is refused one file outside the project: the next task still starts"; then
  project "Hello page:claude:implement" "Other page:claude:implement"; own_yes claude; allow
  python3 -c 'import json; p=".forge/tasks/T-002.json"; t=json.load(open(p)); t["depends_on"]=[]; json.dump(t,open(p,"w"))'
  cases '{"Hello page": [["write", "/w/outside.md"]], "Other page": [["write", "@other.md"]]}'
  forge run --parallel 1 < /dev/null > /w/out 2>&1; is exit $? 1; is T-001 "$(state T-001)" failed; is T-002 "$(state T-002)" completed
fi
kill $MODELS
[ $bad = 0 ] && echo "refused: all pass" || echo "refused: FAILED"
exit $bad
