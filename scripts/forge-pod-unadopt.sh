#!/usr/bin/env bash
# forge-pod-unadopt — standalone rollback of a `forge pod adopt` (consolidation RFC §1.5).
#
# WHY STANDALONE: rollback must work when the forge binary is unavailable (archived, broken,
# mid-upgrade). It restores cosmux's tmux hooks, removes the shim, and removes the adoption journal
# using only a portable file lock (`flock(1)` where present, else `perl` flock(2) — macOS ships no
# flock(1)), `rm`, `tmux`, `python3` — no forge, no jq, no sed/awk on the journal. Every read,
# validation, and mutation of the journal goes through the ONE json parser (python3), so a mixed-tool
# gap (grep/sed sees structure the parser doesn't) cannot reopen.
#
# SAFETY (regate-15 cures):
#   P1-1  FREEZE FIRST — flip the journal to `unadopting` (authority refuses writes) BEFORE touching
#         any hook. Store-write authority is a lock-free journal read.
#   P1-2  FAIL CLOSED per restore — every hook restore is verified by readback.
#   P1-4  RECORDED-HOOK RECONCILIATION — the journal's `steps.hooks` is the authoritative list of
#         what adopt rebound. The freeze PRESERVES that enumeration (flips only `state`, never
#         `hooks:{}`), and every recorded session must be gone, by the word of the adopted tmux, or
#         reachable AND non-forge by live readback before anything is deleted. An absent/truncated backup, or an unparseable journal, fails
#         closed — never delete-then-claim-success while a live pane-died hook is still forge-owned.
#   Same flock(2) PRIMITIVE the binary uses (via flock(1) or perl), acquired BEFORE reading or
#   removing anything (round-9 C5); portable across Linux + macOS.
set -euo pipefail

STATE_HOME="${FORGE_POD_JOURNAL_DIR:-${XDG_STATE_HOME:-$HOME/.local/state}/forge}"
JOURNAL="$STATE_HOME/pod-adoption.json"
LOCK="$STATE_HOME/pod-adoption.lock"
HOOKS="$STATE_HOME/pod-adoption.hooks"
SHIM="${FORGE_POD_SHIM_PATH:-$HOME/.local/bin/cosmux}"
UNSET_SENTINEL=$'\x00UNSET'
# The socket of the tmux whose sessions were adopted. A forge up to v1.10.0 wrote none.
TMUX_RECORD="$STATE_HOME/pod-adoption.tmux"

tmuxc() {
  if [[ -n "${FORGE_POD_TMUX_SOCKET:-}" ]]; then
    tmux -L "$FORGE_POD_TMUX_SOCKET" "$@"
  else
    tmux "$@"
  fi
}

# The tmux id of the session with exactly this name; fails when there is none. `-t <name>` is no lookup
# by name: tmux reads `$x`, `@x` and `%x` as ids, a `;` at the end as the end of the command, and
# `pl` as a session called `plain`.
session_id() {
  local line
  while IFS= read -r line; do
    [[ "${line#* }" == "$1" ]] && { printf '%s\n' "${line%% *}"; return 0; }
  done < <(tmuxc list-sessions -F '#{session_id} #{session_name}' 2>/dev/null)
  return 1
}

# A hook that invokes `pod _pane-recover` / `pod _after-detach` is forge-owned; cosmux's has no
# `pod ` infix. After a full rollback no session hook may be forge-owned.
is_forge_hook() { grep -qE 'pod _pane-recover|pod _after-detach'; }

# places <session id> <hook>: where tmux keeps this hook. `pane-died` belongs to each window, and a session as
# its target means only the window in front. `client-detached` belongs to the session.
places() {
  if [[ "$2" == pane-died ]]; then tmuxc list-windows -t "$1" -F '#{window_id}'; else printf '%s\n' "$1"; fi
}

# hooks_at <window or session id> <hook>: its lines, `pane-died[0] <value>`. Some versions answer "invalid
# option" for a hook that is not set. Any other error proves nothing, so it fails.
hooks_at() {
  local shown
  if ! shown="$(tmuxc show-options -t "$1" "$2" 2>&1)"; then
    [[ "$shown" == *"invalid option"* || "$shown" == *"unknown option"* ]]
    return
  fi
  printf '%s\n' "$shown"
}

# forge_lines <window or session id> <hook>: the names of forge's hooks there, such as `pane-died[0]`.
forge_lines() {
  local shown line
  shown="$(hooks_at "$1" "$2")" || return 1
  while IFS= read -r line; do
    if [[ "$line" == "$2["*"] "* ]] && is_forge_hook <<<"$line"; then printf '%s\n' "${line%%] *}]"; fi
  done <<<"$shown"
}

# off_forge <session id> <hook>: succeeds only when tmux shows the hooks of every window and none is forge's.
off_forge() {
  local place there lines
  there="$(places "$1" "$2" 2>/dev/null)" || return 1
  while IFS= read -r place; do
    lines="$(forge_lines "$place" "$2")" || return 1
    [[ -z "$lines" ]] || return 1
  done <<<"$there"
}

# set_line <window or session id> <hook line> <value>
set_line() {
  if [[ "$3" == "$UNSET_SENTINEL" ]]; then tmuxc set-hook -u -t "$1" "$2"; else tmuxc set-hook -t "$1" "$2" "$3"; fi 2>/dev/null
}

# has_value <window or session id> <hook> <value>
has_value() {
  local shown line
  shown="$(hooks_at "$1" "$2")" || return 1
  while IFS= read -r line; do [[ "$line" == "$2["*"] $3" ]] && [[ "${line#*] }" == "$3" ]] && return 0; done <<<"$shown"
  return 1
}

# put_back <window or session id> <hook> <value>: at the place of forge's hook. A run before this one can have
# done it already. Other hooks in the same window stay.
put_back() {
  local lines
  has_value "$1" "$2" "$3" && return 0
  lines="$(forge_lines "$1" "$2")" || return 1
  if [[ -n "$lines" ]]; then
    set_line "$1" "${lines%%$'\n'*}" "$3"
  elif [[ "$3" != "$UNSET_SENTINEL" ]]; then
    tmuxc set-hook -a -t "$1" "$2" "$3" 2>/dev/null
  fi
}

# The sessions adopt recorded under steps.hooks — the authoritative "these were rebound" list.
# Validate the journal as REAL JSON + schema and print its recorded hook sessions, one per line.
# Exit 0 (+ sessions on stdout) only when the journal parses AND matches schema v1; exit 1 on any
# parse/schema error; exit 3 when no validator is available.
#
# regate-15 round-2 P1: a grep-for-tokens + awk/sed gate is NOT parsing — a journal missing its final
# brace but still containing the `state`/`hooks` tokens passed it, and the awk scanner happily
# extracted a session, so the script deleted a malformed authority journal and claimed success. Real
# JSON parsing is the only defensible gate against arbitrary structural corruption (not just prefix
# truncation). jq was excluded by the RFC; python3 is present fleet-wide (declared dep amendment:
# flock+rm+tmux+python3). If python3 is somehow absent, the script FAILS CLOSED rather than guessing.
validate_and_list_hooks() {
  command -v python3 >/dev/null 2>&1 || return 3
  python3 - "$JOURNAL" <<'PY'
import json, sys
try:
    with open(sys.argv[1]) as f:
        j = json.load(f)
except Exception:
    sys.exit(1)
if not isinstance(j, dict) or j.get("schema") != 1:
    sys.exit(1)
if j.get("state") not in ("adopting", "adopted", "unadopting"):
    sys.exit(1)
steps = j.get("steps")
if not isinstance(steps, dict):
    sys.exit(1)
hooks = steps.get("hooks", {})
if not isinstance(hooks, dict):
    sys.exit(1)
for k in hooks:
    if isinstance(k, str) and k:
        print(k)
PY
}

# Freeze authority to `unadopting` via a PARSED, atomic JSON mutation — the SAME parser as
# validation, never a line-oriented sed. Preserves every other field (incl. steps.hooks). Writes a
# sibling temp file, fsyncs, and atomically renames. Exit 1 on any error; 3 if no python3.
freeze_to_unadopting() {
  command -v python3 >/dev/null 2>&1 || return 3
  python3 - "$JOURNAL" <<'PY'
import json, os, sys, tempfile
path = sys.argv[1]
try:
    with open(path) as f:
        j = json.load(f)
except Exception:
    sys.exit(1)
if not isinstance(j, dict):
    sys.exit(1)
j["state"] = "unadopting"
d = os.path.dirname(path) or "."
fd, tmp = tempfile.mkstemp(dir=d, prefix=".pod-adoption.freeze.")
try:
    with os.fdopen(fd, "w") as f:
        json.dump(j, f, indent=2)
        f.write("\n")
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, path)
except Exception:
    try:
        os.unlink(tmp)
    except OSError:
        pass
    sys.exit(1)
PY
}

# Re-read the frozen journal with the SAME parser and print its `state` — the post-freeze check.
journal_state() {
  command -v python3 >/dev/null 2>&1 || return 3
  python3 - "$JOURNAL" <<'PY'
import json, sys
try:
    with open(sys.argv[1]) as f:
        j = json.load(f)
except Exception:
    sys.exit(1)
print(j.get("state", "") if isinstance(j, dict) else "")
PY
}

mkdir -p "$STATE_HOME"
[[ -e "$LOCK" ]] || : >"$LOCK"

# --- Acquire the SINGLE §1.5 lock ($LOCK — the SAME file the binary flock(2)s), a BLOCKING acquire
# held across the whole RMW below. Both mechanisms use the flock(2) PRIMITIVE, so either interlocks
# with the binary's `libc::flock()` — a live adopt/recover BLOCKS this rollback instead of racing it
# (round-9 C5). macOS ships no `flock(1)`, so we fall back to `perl`, whose `flock` is native
# flock(2) on macOS and Linux both. Same lock file, same primitive, same blocking RMW — no weakening.
#   FLOCK path (Linux, gate-cleared): flock(1) locks the shell's own fd 9 and returns; fd 9 stays
#     open so the lock is held until this script exits.
#   PERL path (portable):  re-exec through perl, which flock(2)-locks the file and — with
#     close-on-exec cleared ($^F) so the locked fd survives exec — execs this script back; the
#     inherited fd holds the lock for the RMW, releasing only on exit. FORGE_POD_LOCK_HELD marks the
#     re-exec'd instance so it does not lock again.
# FORGE_POD_LOCK_MECH (test seam): auto (default) | flock | perl — forces a mechanism so the perl
# path (the macOS behavior) is exercisable on a Linux host that also has flock(1).
LOCK_MECH="${FORGE_POD_LOCK_MECH:-auto}"
if [[ "$LOCK_MECH" == "auto" ]]; then
  if command -v flock >/dev/null 2>&1; then LOCK_MECH=flock; else LOCK_MECH=perl; fi
fi

if [[ "$LOCK_MECH" == "flock" ]]; then
  command -v flock >/dev/null 2>&1 || {
    echo "forge-pod-unadopt: FAIL — flock(1) requested but not found on PATH" >&2
    exit 1
  }
  exec 9>"$LOCK"
  flock 9   # BLOCK until free: if the binary holds it, we wait.
elif [[ -z "${FORGE_POD_LOCK_HELD:-}" ]]; then
  command -v perl >/dev/null 2>&1 || {
    echo "forge-pod-unadopt: FAIL — perl is required for the portable pod lock but was not found; refusing to run unlocked" >&2
    exit 1
  }
  export FORGE_POD_LOCK_HELD=1
  exec perl -MFcntl=:flock -e '
    $^F = 255;                                  # keep the lock fd out of close-on-exec range
    open(my $fh, ">>", $ARGV[0]) or die "forge-pod-unadopt: open lock $ARGV[0]: $!\n";
    flock($fh, LOCK_EX)          or die "forge-pod-unadopt: flock: $!\n";   # BLOCK until free
    shift @ARGV;                                 # drop the lock path; re-exec ($0 @args)
    exec { $ARGV[0] } @ARGV      or die "forge-pod-unadopt: re-exec: $!\n";
  ' "$LOCK" "$0" "$@"
fi
# (Re-exec'd perl instance: FORGE_POD_LOCK_HELD is set and the locked fd is inherited — fall through.)

if [[ ! -e "$JOURNAL" ]]; then
  echo "forge-pod-unadopt: no adoption journal at $JOURNAL — nothing to roll back"
  exit 0
fi

# --- P1 (round-2): REAL JSON/schema validation BEFORE the freeze or any extraction. A journal we
# cannot fully parse cannot tell us what to restore → fail closed, DON'T touch it.
VRC=0
RECORDED_RAW="$(validate_and_list_hooks)" || VRC=$?
if [[ "$VRC" -ne 0 ]]; then
  if [[ "$VRC" -eq 3 ]]; then
    echo "forge-pod-unadopt: FAIL — python3 is required to validate the adoption journal; preserving journal+shim" >&2
  else
    echo "forge-pod-unadopt: FAIL — adoption journal failed JSON/schema validation (malformed/truncated); preserving journal+shim" >&2
  fi
  exit 1
fi
RECORDED=()
while IFS= read -r line; do
  [[ -n "$line" ]] && RECORDED+=("$line")
done <<<"$RECORDED_RAW"

# --- P1-1 + round-3 P1: FREEZE authority via a PARSED, atomic JSON mutation, then RE-READ and
# REFUSE unless the freeze actually took. The old line-oriented sed silently no-opped on valid JSON
# whose `state` key and value straddled two lines — hooks then rolled back while the journal still
# read `adopted` (dual-writer). The freeze now uses the SAME json parser as validation, and NO tmux
# op runs until a fresh parse of the frozen file explicitly reads `unadopting`.
if ! freeze_to_unadopting; then
  echo "forge-pod-unadopt: FAIL — could not freeze authority to unadopting; preserving journal+shim" >&2
  exit 1
fi
FROZEN_STATE="$(journal_state)" || {
  echo "forge-pod-unadopt: FAIL — could not re-read the frozen journal; preserving journal+shim" >&2
  exit 1
}
if [[ "$FROZEN_STATE" != "unadopting" ]]; then
  echo "forge-pod-unadopt: FAIL — freeze did not take (state='$FROZEN_STATE'); refusing to touch any hook" >&2
  exit 1
fi

FAILED=0

# --- What tmux says it has. A session that has ended took its hooks with it, so there is nothing to put
# back. A server that does not run has no session left. Any other failure says nothing: fail closed, and
# so with another tmux than the adopted one.
SESSIONS=""
# The run of this tmux, and the ids of its windows and sessions. A new run gives out the same ids again.
SERVER="" PLACES=""
if LIST="$(tmuxc list-sessions -F '#{session_id} #{session_name}' 2>&1)"; then
  while IFS= read -r line; do SESSIONS+="${line#* }"$'\n'; done <<<"$LIST"
  SERVER="$(tmuxc display-message -p '#{pid}.#{start_time}' 2>/dev/null)" || SERVER=""
  PLACES="$(tmuxc list-windows -a -F '#{window_id} #{session_id}' 2>/dev/null)" || PLACES=""
  socket=""
  [[ ! -f "$TMUX_RECORD" ]] || socket="$(tmuxc display-message -p '#{socket_path}' 2>/dev/null)" || socket=""
else
  case "$LIST" in
    "no server running on "*) socket="${LIST#no server running on }" ;;
    "error connecting to "*" (No such file or directory)")
      socket="${LIST#error connecting to }"
      socket="${socket% (No such file or directory)}"
      ;;
    *)
      echo "forge-pod-unadopt: FAIL — tmux does not answer: $LIST. Journal (frozen 'unadopting'), backup and shim preserved" >&2
      exit 1
      ;;
  esac
fi
if [[ -f "$TMUX_RECORD" ]] && [[ "$(cat "$TMUX_RECORD")" != "$socket" ]]; then
  echo "forge-pod-unadopt: FAIL — the sessions were adopted in the tmux on $(cat "$TMUX_RECORD"), and this is the one on $socket. Run this where the other one answers, for example with the same TMUX_TMPDIR. Journal (frozen 'unadopting'), backup and shim preserved" >&2
  exit 1
fi
is_live() { [[ -n "$SESSIONS" ]] && grep -qxF -e "$1" <<<"$SESSIONS"; }

# gone <session>: it has ended. Not when it only has another name now: its hooks would still call forge.
# The name of the log file stands in the hook as forge wrote it.
GONE=()
gone() {
  local name id hook shown log other place
  is_live "$1" && return 1
  for name in "${GONE[@]:-}"; do [[ "$name" == "$1" ]] && return 0; done
  log="/tmp/forge-pod-$(printf '%s' "$1" | python3 -c 'import re,sys; sys.stdout.write(re.sub(r"[^A-Za-z0-9_-]", "_", sys.stdin.buffer.read().decode("utf-8", "surrogateescape")))').log"
  while IFS= read -r name; do
    [[ -z "$name" ]] && continue
    for other in "${RECORDED[@]:-}"; do [[ "$other" == "$name" ]] && continue 2; done
    id="$(session_id "$name")" || continue
    for hook in pane-died client-detached; do
      shown="$(places "$id" "$hook" 2>/dev/null | while IFS= read -r place; do hooks_at "$place" "$hook" || true; done)" || continue
      if grep -F -e "$log" <<<"$shown" | is_forge_hook; then
        echo "forge-pod-unadopt: FAIL — the session '$name' was called '$1' at the adoption, and its hooks still call forge. Give it the old name for a moment (tmux rename-session), then run this again" >&2
        return 1
      fi
    done
  done <<<"$SESSIONS"
  GONE+=("$1")
  echo "forge-pod-unadopt: the session '$1' has ended since, so it has no hook to put back"
}

# --- P1-2: restore each captured hook, verified by readback. First into the very window where it was: its id
# counts as long as this is the same run of tmux. What forge still has in the session after that gets the old
# value too: a forge up to v1.10.0 wrote down no window, and a pod that was started anew has other ones.
in_place() { [[ -n "$SERVER" && "$2" == "$SERVER" ]] && grep -qxF -e "$1" <<<"${PLACES// /$'\n'}"; }
if [[ -f "$HOOKS" ]]; then
  # First whether all sessions are known, before any hook is touched.
  while IFS=$'\t' read -r session hook value place server || [[ -n "${session:-}" ]]; do
    [[ -z "${hook:-}" ]] || is_live "$session" || gone "$session" || FAILED=1
  done <"$HOOKS"
  if [[ "$FAILED" -ne 0 ]]; then
    echo "forge-pod-unadopt: rollback NOT BEGUN — journal (frozen 'unadopting', ledger intact), backup, and shim preserved" >&2
    exit 1
  fi
  while IFS=$'\t' read -r session hook value place server || [[ -n "${session:-}" ]]; do
    [[ -n "${place:-}" ]] && in_place "$place" "$server" || continue
    put_back "$place" "$hook" "$value" || { FAILED=1; echo "forge-pod-unadopt: FAIL — set $session/$hook" >&2; }
  done <"$HOOKS"
  while IFS=$'\t' read -r session hook value place server || [[ -n "${session:-}" ]]; do
    if [[ -z "${hook:-}" ]]; then
      # A forge up to v1.10.0 wrote a second hook of the same window on a line of its own.
      [[ -z "${session:-}" ]] || echo "forge-pod-unadopt: a second hook beside that of cosmux goes nowhere: $session"
      continue
    fi
    gone "$session" && continue
    if ! id="$(session_id "$session")"; then
      echo "forge-pod-unadopt: FAIL — session '$session' unreachable; cannot verify restore" >&2
      FAILED=1; continue
    fi
    left=0 back=0
    while IFS= read -r at; do
      while IFS= read -r line; do
        [[ -z "$line" ]] && continue
        left=1
        set_line "$at" "$line" "$value" || { FAILED=1; echo "forge-pod-unadopt: FAIL — set $session/$hook" >&2; }
      done <<<"$(forge_lines "$at" "$hook")"
      ! has_value "$at" "$hook" "$value" || back=1
    done <<<"$(places "$id" "$hook" 2>/dev/null)"
    if ! off_forge "$id" "$hook"; then
      echo "forge-pod-unadopt: FAIL — $session/$hook still forge-owned after restore, or unreadable" >&2
      FAILED=1
    elif [[ "$value" != "$UNSET_SENTINEL" ]] && ! { [[ -n "${place:-}" ]] && in_place "$place" "$server"; }; then
      # The window was closed since, or an older forge did not write down which one it was.
      if [[ "$back" -eq 0 ]] || [[ "$left" -eq 0 && -n "${server:-}" && "$server" == "$SERVER" ]]; then
        echo "forge-pod-unadopt: a $hook hook of the session '$session' goes nowhere: its window, or forge's hook in it, is not there any more. It was: $value"
      fi
    fi
  done <"$HOOKS"
fi

# --- P1-4: RECONCILE every RECORDED session against live readback, independent of the backup. An
# absent/truncated backup that skipped a recorded session is caught here: the session is still
# forge-owned (or unreachable) → fail closed.
for session in "${RECORDED[@]:-}"; do
  [[ -z "$session" ]] && continue
  gone "$session" && continue
  if ! id="$(session_id "$session")"; then
    echo "forge-pod-unadopt: FAIL — recorded session '$session' unreachable; cannot confirm rollback" >&2
    FAILED=1; continue
  fi
  for hook in pane-died client-detached; do
    if ! off_forge "$id" "$hook"; then
      echo "forge-pod-unadopt: FAIL — recorded session '$session' $hook still forge-owned (backup absent/incomplete?), or unreadable" >&2
      FAILED=1
    fi
  done
done

if [[ "$FAILED" -ne 0 ]]; then
  echo "forge-pod-unadopt: rollback INCOMPLETE — journal (frozen 'unadopting', ledger intact), backup, and shim preserved; re-run once tmux/backup are complete" >&2
  exit 1
fi

# Every recorded hook is verified non-forge. Remove the shim, then backup, then journal LAST.
# Only our own shim is removed: a program that somebody has put there stays. What this adoption had put
# aside comes back. The same rules as in the binary: our script is known by its second line; what cannot be
# read can be either, so nothing is cleared; a link to our script was left by a forge up to v1.9.1.
is_our_shim() { LC_ALL=C sed -n '2{p;q;}' "$1" | grep -qa '^# forge pod adoption shim'; }
SHIM_SAID="no shim was there"
if [[ -L "$SHIM" && -f "$SHIM" && -r "$SHIM" ]] && is_our_shim "$SHIM"; then
  rm -f "$SHIM"
  SHIM_SAID="the link to an old shim removed, the file behind it stays"
elif [[ -f "$SHIM" && ! -L "$SHIM" && ! -r "$SHIM" ]]; then
  echo "forge-pod-unadopt: FAIL — $SHIM cannot be read, so it may be the shim; make it readable or move it away, then run this again. Journal (frozen 'unadopting') and backup preserved" >&2
  exit 1
elif [[ -f "$SHIM" && ! -L "$SHIM" ]] && is_our_shim "$SHIM"; then
  rm -f "$SHIM"
  SHIM_SAID="shim removed"
elif [[ -e "$SHIM" || -L "$SHIM" ]]; then
  SHIM_SAID="$SHIM is not forge's and stays"
fi
KEPT="$SHIM.before-forge"
KEPT_RECORD="$STATE_HOME/pod-adoption.kept"
if [[ -e "$KEPT_RECORD" ]] && [[ -e "$KEPT" || -L "$KEPT" ]]; then
  if [[ -e "$SHIM" || -L "$SHIM" ]]; then
    SHIM_SAID="$SHIM_SAID, $KEPT stays beside it"
  else
    mv "$KEPT" "$SHIM"
    SHIM_SAID="$SHIM_SAID, what was there before is back"
  fi
fi
if [[ "${#GONE[@]}" -gt 0 && -z "$SESSIONS" ]]; then
  echo "forge-pod-unadopt: asked was the tmux on $socket, which has no session any more. If you have sessions in another one, end them and start them again: their hooks still call forge"
fi
rm -f "$KEPT_RECORD" "$TMUX_RECORD"
rm -f "$HOOKS"
rm -f "$JOURNAL"

echo "forge-pod-unadopt: rolled back — every recorded cosmux hook that is still there restored (verified), $SHIM_SAID, journal cleared"
