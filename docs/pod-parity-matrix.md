# `forge pod` ↔ cosmux v0.4.2 Parity Matrix

**Status**: current as of forge-orchestrator `main`
**Reference**: cosmux v0.4.2 (`~/projects/cosmux`, Apache-2.0)
**Verified by**: `tests/pod_parity.rs` (14 synthetic pod shapes) + `tests/doctor_integration.rs`

`forge pod` vendors cosmux's core and operates on the **same store and the same pod locations, in
place** — `~/.cosmux/state.json`, `~/.config/cosmux/templates/`, and the legacy search order. A
`forge pod` invocation and a `cosmux` invocation see the same files. There is no import step and no
new store path.

## Verb matrix — 11 public + 2 hidden

| Verb | Flags | Exit codes | Parity |
|---|---|---|---|
| `start <name>` | `--force`, `--attach` | 0 ok · 1 error | Full |
| `stop <name>` | — | 0 ok · 1 error | Full |
| `list` | — | 0 ok · 1 error | Full |
| `validate <name>` | — | 0 valid · 1 invalid | Full |
| `show <name>` | — | 0 ok · 1 error | Full |
| `state` (alias **`hud`**) | — | 0 ok · 1 error | Full — see alias note |
| `ps` | — | 0 ok · 1 error | Full |
| `gc` | — | 0 ok · 1 error | Full |
| `reload <name>` | `--force` | 0 ok · 1 error | Full |
| `completions <shell>` | bash·zsh·fish·powershell·elvish | 0 ok | Full |
| `preflight [pod]` | `--against <path>` | 0 covered · **2 uncovered or empty parse** · 1 error | Full |
| `_pane-recover <session>` | hidden | 0 ok · 1 error | Differs on purpose — see the deviations |
| `_after-detach <session>` | hidden | 0 ok · 1 error | Full |

### `hud` is an alias, not a verb

cosmux registers `hud` as an alias of `state`, and nxtg users type both. It is preserved as an
alias here so **there is no behaviour change for them**. An earlier draft of the directive listed
`hud` as a 12th verb; it is not, and `tests/pod_parity.rs::hud_is_an_alias_of_state_not_a_separate_verb`
asserts the two produce identical output and exit codes.

### `preflight` exit 2 is load-bearing

`preflight` distinguishes **"ran and found gaps" (2)** from **"could not run" (1)**. An **empty
target set is a hard failure (2), never a pass** — a check that extracted nothing has not verified
coverage. That rule exists because of an incident where a team pane went 9 hours
silent after a pod YAML omitted a window the heartbeat targeted.

## Deliberate deviations

| Area | cosmux | forge | Why |
|---|---|---|---|
| Binary / prefix | `cosmux <verb>` | `forge pod <verb>` | Namespaced under the existing CLI |
| Hook command | `cosmux _pane-recover` | `forge pod _pane-recover` | Hooks installed on pods **forge** spawns point at forge. Rebinding *existing* cosmux sessions is a separate, gated migration step. |
| `start` of a pod that runs and is on no list | — | Puts it on the list, when its windows are those of the file; 0 | A forge up to v1.10.0 started pods it could not write down |
| Which windows recover | The one in front at `start` | Every window. Forge sets the hook and `remain-on-exit` for each, by its tmux id | tmux keeps `pane-died` per window; with the session as the target it means the window in front |
| Which command a dead pane gets | By the number tmux gives the pane, minus one | By a mark that `start` puts on the pane (`@forge_pane`). Without a mark, by its place, when the window has the panes of the list and its name is there once. Else the pane stays dead, and the log says why | The default `pane-base-index` of tmux is 0: cosmux then starts the command of the pane before it, in the folder of that one. A pane that forge is not sure of gets no command |
| Hook log path | `/tmp/cosmux-<session>.log` | `/tmp/forge-pod-<session>.log` | Avoids two tools appending to one file |
| Pane `task:` | — | optional `.forge` task binding | New capability; `skip_serializing_if` keeps it out of files cosmux reads |
| Date formatting | hand-rolled civil-date arithmetic | `chrono` | Same ISO-8601 `Z` output; forge already depends on chrono |
| Logging | `log` + `env_logger` | `tracing` | Already present in forge; messages preserved |
| `~user` expansion | `shellexpand::tilde` | leading `~` / `~/` only | Vendored to avoid a dependency; `~user` is unused by every pod config |

### What tmux 3.2a does by itself

tmux 3.2a does not run the `pane-died` hook each time a program ends, with or without forge. The pane then stays
dead until the next pane of the pod ends, which brings back both. tmux 3.5a and 3.6b ran it each time.

## Dependency delta

**+2 dependencies declared, 0 new crates compiled** (`clap_complete`, `libc`):

| Dep | Disposition | Instrument |
|---|---|---|
| `clap_complete` | **added (1 new crate)** | Required by the `completions` verb; FPL ruled the parity contract outranks dependency minimization |
| `libc` | **declared direct — 0 new crates** | `flock(2)` for the §1.5 adoption journal lock (`journal.rs`). Already resolved transitively before this change: `grep -A1 'name = "libc"' Cargo.lock` → `0.2.180`, so declaring it grows `Cargo.lock` by one line and compiles nothing new. Declared so the direct use is not silent. |
| `shell-words` | **not added — dead upstream** | `grep -rn "shell_words\|shell-words" --include=*.rs` over the whole cosmux tree returns nothing. Declared in its `Cargo.toml`, referenced by zero lines of its source. |
| `shellexpand` | **not added — vendored** | One call site (`config.rs:110`). Replaced by `pod::config::expand_path`. |
| `log`, `env_logger` | **dropped** | → `tracing`, already a forge dependency |

## Test-isolation seams (production behaviour unchanged)

Both default to the live location, so production is byte-identical to cosmux. They exist because
the two live surfaces here are destructive to touch from a test.

| Env var | Default | Purpose |
|---|---|---|
| `FORGE_POD_STATE_DIR` | `~/.cosmux` | Redirect the store. Under `cfg(test)` a write outside the temp dir **panics** — an override alone is not enough when the default is destructive. |
| `FORGE_POD_TMUX_SOCKET` | *(unset — default server)* | `tmux -L <socket>`, so no test can reach the operator's real tmux server. |
| `FORGE_POD_TEMPLATE_DIR` | `~/.config/cosmux/templates` | Redirect template lookup. |
| `FORGE_POD_FLEET_DIR` | `~/ASIF` | The folder with your pods (`infra/tmux/<name>.yaml`) and heartbeat scripts (`scripts/`). It comes from your shell or `~/.forge/.env`, never from a project's `.env`. |

## How parity is verified

`tests/pod_parity.rs` runs against 14 synthetic pod shapes
(`tests/fixtures/pods/`):

- all 14 shapes validate;
- `show` output is byte-identical across repeated runs (a non-deterministic plan could not be
  compared against cosmux at all);
- every declared window and pane survives the resolve — a dropped window is precisely the incident
  `preflight` exists to catch;
- `validate` / `show` / `ps` / `state` leave the store byte-identical;
- `hud` and `state` are indistinguishable;
- `preflight` exits 2 on an empty target set;
- tmux absent produces a named error (`tmux not found`), exit 1, no panic.

Parity is asserted on the **side-effect-free** surface plus the pure `spawn_plan`, which computes
the full tmux argument sequence without executing anything. Asserting `start`/`stop` parity by
observing a real tmux server would require touching the live fleet sessions this work is
constrained not to touch.

## Migration surface (§1.5) — implemented

`forge pod adopt` / `unadopt` / `adopt --repair` / `adopt --abort` and the standalone
`scripts/forge-pod-unadopt.sh` implement the consolidation RFC §1.5 adoption protocol. These are
**forge-only additions** (cosmux has no equivalent), not parity verbs.

| Surface | Flags | Exit codes | Behaviour |
|---|---|---|---|
| `adopt` | `--repair`, `--abort` | 0 ok · 1 error/refused | Preflight → write `adopting` → install shim → rebind live cosmux hooks → drain recoveries → terminal commit. Idempotent: re-run resumes. |
| `unadopt` | — | 0 ok · 1 error | Restore hooks from backup, remove shim, clear journal. A session that has ended since has no hook to put back; another tmux than the adopted one, or one that does not answer, is an error. |
| `scripts/forge-pod-unadopt.sh` | — | 0 ok · 1 error | Standalone rollback: `flock` + `rm` + `tmux`, no forge binary. Same lock as the binary. |

**Without an adoption** forge writes the list only where no cosmux can: no program `cosmux` on `PATH` or in
`~/bin`, `~/.local/bin`, `~/.cargo/bin`, `/usr/local/bin`, `/opt/homebrew/bin`; no tmux session whose hooks
call it; and no list that forge did not begin (`pod-list.own` beside the journal says which one it began).
What cannot be looked up counts as cosmux. Then `start`, `stop`, `reload` and `gc` refuse before they touch
anything. See `src/pod/alone.rs`.

Beside a cosmux, authority is the transition journal (`~/.local/state/forge/pod-adoption.json`, schema v1): until it
reads terminal `adopted`, every forge pod-store write is refused and cosmux is the sole writer. After it,
forge is, as long as its script stands at `~/.local/bin/cosmux`: when another program stands there, such as
cosmux installed anew, forge refuses to start, stop, reload or drop a pod and says how to go on. See
`src/pod/journal.rs` and `src/pod/adopt.rs`.

**Verified by** `tests/pod_adopt.rs` (6 cases against a private tmux socket): full adopt rebinds
cosmux hooks + installs shim + reaches terminal; the standalone script and `forge unadopt` both
restore the captured originals; a crash injected at every ledger sub-point resumes to a single
writer; `--repair` rolls a corrupt journal back to unadopted; and the standalone script **blocks**
on a held lock rather than racing it.

Still gated to the ecosystem repo (not this repo): archiving the cosmux binary/repo itself, which
is gated on `forge pod adopt` exiting 0 across the live fleet.
