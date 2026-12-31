# CLAUDE.md — Forge Orchestrator

Universal orchestration engine for AI-powered development. Single Rust binary (`forge`) that decomposes specs into tasks, dispatches them to Claude/Codex/agy (Antigravity CLI), and reconciles results.

## Quick Reference

```bash
# Build
cargo build --release          # Optimized binary (LTO + strip)

# Test
cargo test                     # Full suite; the summary lines print the current count
cargo clippy --all-targets -- -D warnings # Lint, as CI runs it

# Run
cargo run -- init              # Initialize .forge/ in a project
cargo run -- plan --generate   # Generate plan from SPEC.md
cargo run -- dashboard --pty   # TUI dashboard with native agent TUIs
cargo run -- mcp               # Start MCP server (stdio JSON-RPC 2.0)
cargo run -- status            # Task board + event log
cargo run -- uat               # Interactive UAT TUI
```

**IMPORTANT:** Stop any running `forge` before replacing its binary — "Text file busy" error otherwise.

## Architecture

```
src/
├── main.rs              # Entry: tokio + clap CLI
├── cli/                 # Command handlers (init, plan, run, start, dashboard, status,
│                        #   sync, mcp, config, verify, uat)
├── consent.rs           # The user's yes before a project starts agents or checks (~/.forge/allowed/)
├── core/                # Deterministic engine
│   ├── state.rs         #   .forge/state.json — project metadata, auth modes, locks
│   ├── task.rs          #   Task lifecycle — Pending→InProgress→Completed/Failed
│   ├── event.rs         #   .forge/events.jsonl — append-only audit trail
│   ├── governance.rs    #   5-dimension health score + drift detection
│   ├── knowledge.rs     #   .forge/knowledge/ — research/decisions/learnings/patterns
│   ├── finding.rs       #   UAT findings with severity classification
│   └── plan.rs          #   .forge/plan.md + plan.yaml
├── adapters/            # AI tool adapters (Claude, Codex, agy)
│   ├── mod.rs           #   ToolAdapter trait (render_config, build_command, ready_pattern)
│   ├── claude.rs        #   Writes CLAUDE.md, smart --allowedTools by task type
│   ├── codex.rs         #   Writes AGENTS.md, codex --task-mode
│   └── gemini.rs        #   Writes ANTIGRAVITY.md, launches agy (name kept for the `gemini` agent id)
├── mcp/                 # MCP server (stdio transport, 12 tools)
│   ├── server.rs        #   JSON-RPC 2.0 dispatcher
│   ├── tools.rs         #   Tool implementations
│   └── protocol.rs      #   Type definitions
├── tui/                 # Terminal UI (ratatui + crossterm)
│   ├── app.rs           #   Dashboard state + execution engine (largest module)
│   ├── ui.rs            #   Rendering (task board, agent panes, event log)
│   ├── pty_session.rs   #   PTY allocation + vt100 terminal emulator
│   ├── uat_app.rs       #   UAT TUI state machine
│   └── uat_ui.rs        #   UAT TUI rendering
├── brain/               # Pluggable LLM backends
│   ├── mod.rs           #   ForgeBrain trait
│   ├── rule_based.rs    #   Free tier (heuristics, no LLM)
│   └── openai.rs        #   OpenAI API, any model on /v1/chat/completions
└── detect/              # Tool detection (scan PATH for claude, codex, agy)
```

## MCP Tools (12)

forge-orchestrator exposes these tools via `forge mcp` (stdio JSON-RPC 2.0):

| Tool | Purpose |
|------|---------|
| `forge_get_tasks` | List tasks (filter by status) |
| `forge_claim_task` | Claim task for an agent (locks files) |
| `forge_complete_task` | Mark task done (unlocks files, logs event) |
| `forge_get_state` | Full orchestration state |
| `forge_get_plan` | Master plan (plan.md) |
| `forge_capture_knowledge` | Capture learning (auto-classifies) |
| `forge_get_knowledge` | Query knowledge base |
| `forge_check_drift` | Compare work vs. vision (SPEC.md) |
| `forge_get_health` | Comprehensive governance health check |
| `forge_set_project` | Switch active project |
| `forge_get_events` | Query event history (count, task_id, event_type filters) |
| `forge_create_task` | Create one pending task from a title and description; returns its `task_id` |

## Task Model

**Phases:** Build → Verify → Fix (auto-transitions in dashboard)
**Statuses:** Pending → Assigned → InProgress → Completed / Failed / Blocked
**ID Prefixes:** T-xxx (build), V-xxx (verify), F-xxx (fix)

Tasks have: `assigned_to` (agent), `locked_files` (exclusive access), `depends_on` (blocking), `task_type` (design/implement/review/test/document), `acceptance_criteria`.

## Adapter Pattern

Each AI tool has an adapter implementing `ToolAdapter`:

| Method | Purpose |
|--------|---------|
| `render_config()` | Write context file (CLAUDE.md, AGENTS.md, ANTIGRAVITY.md) |
| `build_command()` | CLI command for headless execution |
| `build_command_interactive()` | CLI command for PTY/TUI mode |
| `initial_input()` | Text typed into TUI after startup |
| `ready_pattern()` | Pattern indicating TUI ready for input |

**Ready patterns:** Claude=`"to cycle"`, Codex=`"help you with"`, agy=`"? for shortcuts"`

### Stargate Auto-Approve Contract (MANDATORY)

Every adapter's `build_command_interactive()` MUST pass the tool's auto-approve flag unconditionally in Stargate mode. Agents inside dashboard PTY panes run unattended — they cannot wait for human approval prompts.

| Tool | Auto-Approve Flag | Status |
|------|------------------|--------|
| Claude | `--dangerously-skip-permissions` | Working (v1.3.0+) |
| Codex | `codex exec --sandbox workspace-write -c mcp_servers.forge.*=… --skip-git-repo-check "prompt"` (forge's own MCP tools approved; `--full-auto` was removed in codex-cli 0.162.1) | v1.7.1+, checked by `tests/codex/argv-check.sh` |
| agy (Antigravity CLI) | `--dangerously-skip-permissions` | v1.6.1+ |

**Rule**: When adding a new adapter, the first thing to verify is its unattended-execution flag. If the CLI tool has no such flag, it cannot be used in Stargate mode.

## PTY / Stargate Mode

`--pty` flag launches native agent TUIs inside the dashboard:
- **vt100 crate** for full terminal emulation (cursor, scroll, alt-screen)
- **Ready-pattern detection** polls every 200ms, 300ms grace, text→500ms→Enter
- **Completion detection:** signal file (`.forge/signals/T-xxx-<random>.complete`, a new name for each hand-out) or heuristic (pattern disappear→reappear + 10s min + 3s without a change on the screen, and no command in the background)
- Text and Enter MUST be separate PTY writes

## .forge/ Directory

```
.forge/
├── state.json       # Live state (auth modes, locks, scheduler config)
├── plan.md / .yaml  # Master plan (human + machine readable)
├── events.jsonl     # Append-only audit log
├── tasks/           # T-xxx.md, V-xxx.md, F-xxx.md
├── knowledge/       # decisions/, learnings/, research/, patterns/
├── findings/        # UAT findings (JSON)
├── signals/         # Completion signal files (T-xxx-<random>.complete)
└── uat-status.json  # Persistent UAT pass/fail state
```

## Cross-Repo Integration

```
forge-plugin (Claude Code)  ──stdio MCP──►  forge-orchestrator (this repo, 12 tools)
forge-plugin                ──spawns──►     forge-ui (http://localhost:5050)
forge-orchestrator          ──headless──►   runs CLI or TUI dashboard independently
```

- **forge-plugin** (`../forge-plugin/`): Claude Code plugin (commands, agents, skills). Calls this repo's MCP tools via stdio.
- **forge-ui** (`../v3/`): React dashboard + Infinity Terminal. Visual layer, no code dependency on this repo.
- **MCP is the only integration layer.** No direct imports or shared code between repos.

## Common Mistakes

- Forgetting to stop dashboard before deploying binary ("Text file busy")
- Sending `\n` in PTY input (use spaces — `\n` triggers multiline mode in Claude Code TUI)
- Indexing `self.tasks` by `selected_index` after separate sorting (sort in `reload_tasks()`, not render)
- Calling `schedule_unblocked_tasks()` only on events — also needed in `handle_tick()` for pacing
- Testing ready-pattern without `pattern_disappeared` guard (causes false completion)

## Key Dimensions

- **Language:** Rust, Edition 2024. Minimum Rust 1.91 (`rust-version` in `Cargo.toml`); CI builds on current stable
- **Binary:** release build, LTO, stripped; `binary_bytes` in the release asset `counts.json` is its size
- **Tests:** run `cargo test --locked` for the current count (not hardcoded here; it goes stale)
- **Version:** see `version` in `Cargo.toml` (the single source of truth)
- **Repo:** github.com/nxtg-ai/forge-orchestrator

## Releasing

- Version lives in `Cargo.toml` only. Bump it and commit the refreshed `Cargo.lock` in the same commit: CI builds with `--locked`.
- `CHANGELOG.md` is generated from conventional commit subjects: run `.github/scripts/changelog.py --write` (with `--rev <base> --with "<PR title> (#N)"` on a PR).
- Pushing a `vX.Y.Z` tag runs `release.yml`: it builds every target, smoke-runs each binary, creates the GitHub release with all assets and signed build provenance, then publishes to the MCP Registry and to crates.io (trusted publishing). Do not run `gh release create` or `cargo publish` by hand.
