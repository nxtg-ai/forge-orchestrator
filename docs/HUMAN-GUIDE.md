# Forge Orchestrator — Human Walkthrough

**From zero to AI-orchestrated development in 10 minutes.**

This guide walks you through using Forge to build a real project with Claude Code, with Codex CLI and Antigravity CLI (`agy`) as task runners.

---

## Prerequisites

You need at least ONE of these AI CLIs installed:

| Tool | Install | Auth |
|:-----|:--------|:-----|
| [Claude Code](https://docs.anthropic.com/claude-code) | `npm install -g @anthropic-ai/claude-code` | Claude Max subscription (covers both interactive and headless) |
| [Codex CLI](https://github.com/openai/codex) | `npm install -g @openai/codex` | `codex login` (ChatGPT Pro subscription) |
| [Antigravity CLI (`agy`)](https://antigravity.google/docs) | see the Antigravity CLI docs | sign in as the Antigravity CLI docs describe |

You also need:
- A project that is a **git repository** (`git init` if not already)
- (Optional) An `OPENAI_API_KEY` for AI-powered plan generation

## Step 1: Install Forge

```bash
curl -fsSL https://forge.nxtg.ai/install.sh | sh
```

This address gives the installer of the newest release, and that one installs exactly its own version.

Verify: `forge --version` prints the version, the same as on the [page of the newest release](https://github.com/nxtg-ai/forge-orchestrator/releases/latest).

## Step 2: Initialize Your Project

```bash
cd your-project
forge init
```

This creates a `.forge/` directory with state tracking. Forge auto-detects which AI CLIs you have installed.

**What you'll see:**

```
Detected AI Tools:
  ✓ claude (<version>)
  ✓ codex (<version>)
  ✓ agy (<version>)
...
✓ Forge initialized for your-project
```

Only the tools on your PATH are listed. In task files and config, `agy` keeps the agent id `gemini`.

## Step 3: Write Your Spec

Create a `SPEC.md` file in your project root. This is your vision document — what you want to build.

```markdown
# User accounts

A REST API for managing user accounts.

## Registration
A user registers with email and password. Passwords are stored as hashes.

Acceptance criteria:
- An email can register only once
- A password shorter than 10 characters is refused

Files: src/register.ts

## Login
Depends on: Registration
A user logs in and gets a JWT that is valid for one hour.
```

Each heading that starts with `## ` becomes one task. The agent gets the text below it, and the list under "Acceptance criteria" (from v1.11.0 on also without an OpenAI account). `Depends on:` names the heading that comes first, and `Files:` the files that the task touches.

**The more detailed your spec, the better the plan.**

## Step 4: Configure the Brain (Optional but Recommended)

The default brain uses keyword heuristics (free, offline). For better plans:

```bash
# Set your OpenAI API key
echo "OPENAI_API_KEY=sk-..." >> .env

# Switch to the OpenAI brain
forge config brain openai
forge config brain.model gpt-6-luna    # the default, low price; gpt-6.2-sol is stronger
```

Without `brain.model` forge takes gpt-6-luna. Any model works that OpenAI offers on `/v1/chat/completions`. OpenAI switches old ones off a few times a year: forge names the day when it knows it, and the command to choose another.

From a project's `.env`, forge reads only `OPENAI_API_KEY`, and uses it only for its own requests to OpenAI: Codex and the other tools that forge starts do not get it. Your own key wins, from the shell first, then from `~/.forge/.env`. Forge ignores the rest of a project's `.env` and says so, by name where a name is safe to show; put those in your shell, or in `~/.forge/.env` if they are for the tools that forge starts.

## Step 5: Generate the Plan

```bash
forge plan --generate
```

This reads your SPEC.md and decomposes it into tasks with:
- Dependencies (which tasks must finish before others can start)
- Agent assignments (architecture → claude, implementation → codex, docs → gemini, which runs `agy`)
- File locks (which files each task will touch; name them with a line `Files: src/a.rs, src/b.rs` under a heading in SPEC.md, or later with `forge task files T-001 src/a.rs`)
- Acceptance criteria

Run it again after you changed SPEC.md (from v1.10.0 on): it adds a task for each new heading and leaves the others. A renamed heading is a new task; the old one stays open and forge names it. When only the text below a heading changed, forge names the task, and `forge task text T-001` takes the new text over (from v1.11.0 on). The `openai` brain words its tasks differently each time, so with it forge asks first; `--add` adds them all without a question.

**What you'll see:**

```
✓ Brain generated 15 tasks from SPEC.md

Task Board:
  T-001: Project scaffolding          [codex]   deps: none
  T-002: Define data models           [claude]  deps: T-001
  T-003: Implement user registration  [codex]   deps: T-002
  ...
```

Review the plan: `forge status` shows the full task board. With the `openai` brain read it once against your SPEC.md before you start: a model can leave out a detail, such as a number.

## Step 6: Authenticate Your AI Tools

Each CLI needs to be logged in before Forge can use it:

```bash
# Claude Code — already authenticated if you're reading this in Claude Code
# Otherwise: needs API credits at console.anthropic.com for headless mode

# Codex CLI — opens browser for OAuth
codex login

# Antigravity CLI (agy): sign in as its docs describe, then check it runs
agy --version
```

**Antigravity (agy) with a key instead of a sign-in.** Forge assumes a sign-in and does not pass a key on until you say so. To use a Gemini API key, set `GEMINI_API_KEY`, and do both of these:

1. Tell forge, in the project: `forge config gemini.auth api`
2. Tell agy, once for all projects: put `"modelProvider": "gemini"` into `~/.gemini/antigravity-cli/settings.json`

With only one of the two, agy still asks for a sign-in or says that the key is missing. From v1.11.1 on, forge names the step that is missing when a task of agy fails.

**Important:** Do NOT set `ANTHROPIC_API_KEY` in your environment — it overrides subscription auth and routes to API billing. All three CLIs use their respective subscriptions for headless execution.

## Step 7: Run Everything

**First decide whether the tools may write.** Until you change it, `forge run`, `forge start` and `forge dashboard` start Claude Code, Codex and Antigravity (agy) read-only, unless the tool's own settings allow more. That is enough for a review. A task that has to write a file or run your tests needs this, in a project you trust:

```bash
forge config claude.permissions yolo   # Claude Code
forge config codex.permissions yolo    # Codex
forge config gemini.permissions yolo   # Antigravity (agy)
```

The tool then writes files and runs commands without asking you, so keep the project in git and look at what it did. `safe` in place of `yolo` takes it back. `forge dashboard --pty` always starts the tools with full permissions.

From v1.11.1 on, forge says before the start which tasks a read-only tool cannot do. It calls such a task "not completed", names the command above, and gives that tool no further task that has to write. In v1.11.0 and older the task was called completed although no file was there.

Forge asks before it runs a project from v1.8.9 on. With an older version (`forge --version`), update first: earlier versions run a project's tasks and checks without asking.

A project you made with `forge init` can start its agents right away; checks that were in the folder already, such as a test script, are shown to you once. A project that came with a `.forge/` folder of its own, from a clone for example, cannot: its tasks, its settings and its scripts were written by someone else. `forge run`, `forge start` and `forge dashboard` then show what would start and ask you once. Forge keeps your answer in `~/.forge/allowed/`, not in the project. It belongs to the folder: before you put another project in the same place, take it back with `forge allow --remove`. It asks again when the project wants more than you allowed: `yolo` permissions, `api` auth, the `pty` dashboard or another check script. New tasks alone are no new question. Only the dashboard runs checks, so it asks about a changed one when you open it, but not with `--watch`. Once it has given an agent a task, it runs the checks as they then are.

Without a terminal, in CI for example, forge cannot ask, so a project you have not allowed runs no task and no check there. Look at the project, then allow it with a command:

```bash
forge allow            # shows what the project may start now, and allows it
forge allow --remove   # takes that back
```

`forge dashboard --watch` shows the tasks and starts nothing by itself.

### Option A: Full Autonomous Mode (Recommended)

```bash
forge start
```

When Claude uses your subscription, `forge start` first stops at a notice about the risk for your account, with both ways to go on.

This launches ALL detected agents in parallel:
- Each agent gets its own thread
- Tasks are auto-claimed based on assignment
- Dependencies are respected (blocked tasks wait)
- Completed tasks unlock the next batch
- A task waits while another one holds a file it names
- Failed tasks are logged and skipped; `forge start` then ends with exit code 1

**What you'll see:**

```
FORGE — Autonomous Orchestration
========================================

  → agents: claude, codex, gemini
  → tasks:  15 total, 0 done, 15 remaining

  [codex] → Executing T-001: Project scaffolding
  [claude] 3 tasks blocked, waiting for dependencies...
  [gemini] 2 tasks blocked, waiting for dependencies...
  [codex] ✓ T-001 completed (45s)
  [codex] → Executing T-003: Implement user registration
  [claude] → Executing T-002: Define data models
  [gemini] 2 tasks blocked, waiting for dependencies...
  ...
```

### Option B: Single Agent

```bash
forge start --agent codex    # Only run codex tasks
```

### Option C: CEO Mode (Fully Autonomous)

```bash
forge start --ceo
```

CEO Mode loops `forge start` until every task is complete (up to 5 passes). Between passes it:
- Resets failed tasks back to `pending` for automatic retry
- Waits 30 seconds before the next pass
- Stops when all tasks are `completed` or the pass limit is hit

This is the "walk away and come back to a finished project" mode.

### Option D: One Task at a Time

```bash
forge run --task T-001 --agent codex
```

## Step 8: Monitor Progress

While `forge start` is running (or after):

```bash
forge status
```

Shows completion percentage, which tasks succeeded/failed, and agent activity.

## Step 9: Review Results

Failed task output is saved to `.forge/results/T-XXX.txt`. Read these to understand what went wrong:

```bash
cat .forge/results/T-003.txt
```

To re-run a failed task, reset its status and run again:

```bash
# Edit .forge/tasks/T-003.json — change "status": "failed" to "status": "pending"
forge run --task T-003 --agent codex
```

## Step 10: Sync and Continue

After tasks complete, sync renders updated config files for each AI tool:

```bash
forge sync
```

This brings the list of tasks in `CLAUDE.md`, `AGENTS.md`, and `ANTIGRAVITY.md` up to date; `forge start` does the same when it ends. Claude Code and Codex read theirs; `agy` does not load `ANTIGRAVITY.md`, which is there for reference.

What you wrote in these files stays (from v1.9.1 on; older versions replace the files):

- **Your own file:** forge does not touch it. Its list of tasks is then in `.forge/context/`. To have your tools read it, add the line `@.forge/context/CLAUDE.md` to your `CLAUDE.md`, and `Read .forge/context/AGENTS.md before you start.` to your `AGENTS.md`.
- **A file that forge made:** its part stands between the lines `<!-- forge:begin ... -->` and `<!-- forge:end -->`. Write your own rules above or below them.
- **Changes between those lines, or a file from an older version:** forge first keeps the file as it was, for example as `CLAUDE.md.before-forge`, and says so.

---

## Common Issues

### "Credit balance is too low" (Claude)

This usually means `ANTHROPIC_API_KEY` is set in your environment, which routes requests to API billing instead of your Max subscription. Fix:

```bash
unset ANTHROPIC_API_KEY   # Remove the API key from your shell
# Also check ~/.forge/.env for ANTHROPIC_API_KEY and remove it
```

If you genuinely hit your subscription usage limit, wait for it to reset or upgrade your plan.

### "Not inside a trusted directory" (Codex)

Your project must be a git repo. Run `git init` in the project root.

### Codex/agy not detected

Run `forge sync` — this re-detects tools. Make sure `codex` and `agy` are in your PATH. (The retired `gemini` binary is not used.)

### All tasks blocked, nothing happening

Check dependencies. If T-001 failed and everything depends on it, nothing else can run. Fix T-001 first.

### Brain timeout on plan generation

The models think before they answer, so a large spec can take minutes. `forge plan` waits up to 5 minutes. For a very large spec, split it into sections.

---

## Typical Session (5 minutes)

```bash
cd my-project
forge init                   # 2 seconds
vim SPEC.md                  # Write your vision
forge plan --generate        # 30-90 seconds (AI decomposes spec)
forge status                 # Review the plan
forge start                  # Launch all agents (runs for minutes to hours)
# ... go get coffee ...
forge status                 # Check progress
# Or for fully hands-off:
forge start --ceo            # Loop until 100% complete, auto-retry failures
```

---

## FAQ

**Q: Do I need all three AI tools?**
No. Forge works with any combination. If you only have Codex, all tasks assigned to Claude or agy (agent id `gemini`) will be blocked. Reassign them in the task JSON files, or use `forge start --agent codex`.

**Q: Does Forge cost money?**
Forge itself is free to use and open source under the Apache License, Version 2.0 (see LICENSE.md and NOTICE). The AI tools have their own billing:
- Plan generation requires an `OPENAI_API_KEY` (or use the free rule-based brain)
- Claude headless mode uses your Max subscription (do NOT set `ANTHROPIC_API_KEY`)
- Codex requires a ChatGPT Pro subscription
- Antigravity CLI (`agy`) works with a Google account sign-in or a Gemini API key (Step 6); see its docs for plans and limits

**Q: Can I edit the plan manually?**
Yes. Tasks are JSON files in `.forge/tasks/`. Edit `assigned_to`, `depends_on`, `status`, or anything else. Forge reads them fresh each time.

**Q: What if an agent writes bad code?**
Review the output in `.forge/results/`. Reset the task to `pending`, adjust the description or acceptance criteria, and re-run. The code is in your git repo — you can always `git diff` or `git reset`.

**Q: Can I use this with MCP (Model Context Protocol)?**
Yes. Add to `.mcp.json`:

```json
{
  "mcpServers": {
    "forge": {
      "type": "stdio",
      "command": "forge",
      "args": ["mcp", "--project", "/full/path/to/project"]
    }
  }
}
```

To pin the server to one project, give a full path here or set `FORGE_PROJECT_ROOT`.

Then your AI tool can call `forge_get_tasks()`, `forge_claim_task()`, etc. natively.
