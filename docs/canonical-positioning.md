# Canonical Positioning — forge-orchestrator

> Source of truth for all surfaces: crates.io description, lib.rs, GitHub README hero,
> forge.nxtg.ai /orchestrator page. Pull from this file — do not maintain copies.
>
> **Live numbers pulled**: 2026-05-03 | v1.5.0 | binary built from clean main

---

## Register 1 — One-liner (≤100 chars, Cargo.toml description, crates.io card)

```
Orchestration for Claude Code on shared repos, with Codex CLI and Antigravity CLI (agy) as task runners — single Rust binary, zero deps.
```

---

## Register 2 — Elevator (2 sentences, social / PR intro)

Running multiple AI coding tools on the same repo without coordination invites conflicts: one tool
refactors a module while another updates tests against the old interface. forge-orchestrator adds
file-level locking, task planning and a shared knowledge base so Claude Code, with Codex CLI and
Antigravity CLI (agy) as task runners, can work the same codebase.

---

## Register 3 — Canonical paragraph (80–150 words, forge.nxtg.ai /orchestrator hero block)

Most multi-agent AI development breaks when tools don't know about each other.
forge-orchestrator is the policy core that makes it work: a single Rust binary with zero
runtime dependencies that coordinates Claude Code on shared codebases, with Codex CLI and Antigravity CLI (agy)
as task runners.
File-level locking keeps a task from starting while another one holds a file it names, in one project on one
computer, so an overlap shows up before the work (up to v1.8.9 only for MCP claims and single-task runs); it
does not stop a tool from writing. A knowledge flywheel captures decisions and patterns across tool sessions
so the next agent starts with context, not from scratch. Drift detection compares completed tasks against the
spec and names those that do not match (up to v1.8.9 only the openai brain gives a score). A
12-tool MCP server lets any connected AI client query and update orchestration state via stdio.
Local-first, no cloud account, no daemon. Runs headless in CI or as a live TUI dashboard.

*(147 words)*

---

## Register 4 — Bullet evidence (install + numbers for landing page / Show HN)

- **Install**: `curl -fsSL https://forge.nxtg.ai/install.sh | sh`
- **Binary**: one file, LTO + stripped; the Linux x86_64 build is static (musl), so it runs on glibc <2.39
- **MCP tools**: 12 — `forge_get_tasks`, `forge_claim_task`, `forge_complete_task`,
  `forge_get_state`, `forge_get_plan`, `forge_capture_knowledge`, `forge_get_knowledge`,
  `forge_check_drift`, `forge_get_health`, `forge_set_project`, `forge_get_events`,
  `forge_create_task`
- **License**: Apache License, Version 2.0 (open source)
- **Version**: 1.5.0
- **Repo**: https://github.com/nxtg-ai/forge-orchestrator

---

## Wedge rationale

The differentiating claim is **multi-tool orchestration** — not speed, not binary size, not Rust.
Single-tool agent frameworks (LangGraph, CrewAI, AutoGen) coordinate agents inside one tool.
forge-orchestrator coordinates across tools that have no native awareness of each other.
Speed and size are supporting evidence that make the claim credible; they are not the wedge.
