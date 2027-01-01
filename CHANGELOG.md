# Changelog

Stage: Alpha (see STAGE)

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

Generated from the conventional-commit subjects merged since the last release tag (`.github/scripts/changelog.py`); CI fails if this block drifts from them.

<!-- changelog:generated unreleased -->
<!-- changelog:end -->

## [1.11.0] - 2027-01-01

**Without an OpenAI account, the agents now get what you wrote in SPEC.md.** Up to v1.10.0 forge took only the name of a heading and its line `Files:`, and an agent was told `Implement: Login` and no more.

**What a plan takes from SPEC.md now:**
- **The text below a heading** goes to the agent that works on the task. You find it in `.forge/tasks/T-001.md`.
- **The list under "Acceptance criteria"** becomes the acceptance criteria of the task.
- **`Depends on: Login`** at the start of a line makes the task wait for the one of that heading.
- Of the text and of the list up to 4,000 characters each go along. If there is more, the task says where the rest is.

**After the upgrade, for a plan you already have:** run `forge plan --generate` once more. No task comes twice. Forge names the open tasks that have no text yet; `forge task text T-001 T-002` takes it over. With `--keep` a task stays as it is.

**After the upgrade, if you use `forge pod`:** run `forge pod reload mypod` once for each pod that runs. Only then does every window have the new protection, and every pane its right command. A reload stops the pod and starts it anew, so whatever runs in its panes ends, the conversations of agents too. Pick a moment when that is fine. If you ran `forge pod adopt` before, run it once more: it takes over the windows that v1.10.0 missed.

**When you change SPEC.md later,** the next plan names the tasks with another text and changes none of them. `forge task text T-001` takes the new text and shows what it replaced.

**What changes for scripts:**
- **A line `Depends on:` with a name that no heading has,** or two tasks that wait for each other, end `forge plan --generate` with 1, and nothing is written. If the line means something else, use other words, such as `Needs: Stripe account`.
- **`forge pod start`, `stop` and `reload` beside a cosmux without an adoption** end with 1 before they touch a session. Up to v1.10.0 they acted first and failed then.
- **MCP clients:** the answer of `forge_claim_task` ends with the text of the task. `forge_get_tasks` says in `spec_text` where to read it.
- **Rust library:** `Task` has the new public field `spec_text`. Code that builds a `Task` by hand has to name it.

**Fixed:**
- **A pane that dies comes back in every window of a pod, with its own command.** Up to v1.10.0 only one window was looked after. And with the default setting of tmux every pane but the first came back with the command, and in the folder, of the pane before it. If forge is not sure which pane it is, it starts nothing and writes the reason into `/tmp/forge-pod-<name>.log`.
- **`forge pod adopt` and `unadopt` see every window.** They saw only the one in front, and said that all was done. A hook of your own beside that of cosmux stays; v1.10.0 lost it.
- **`forge pod unadopt` works after a tmux session has ended,** and after a restart of the computer. Up to v1.10.0 it stopped with an error. An adoption that v1.10.0 left half undone can be finished now.
- **`forge pod` works on a computer without cosmux,** with no adoption. The first `forge pod start` ended with an error, although the pod ran. If you have such a pod: `forge pod start` puts it on the list and starts nothing in it again.
- **Two programs no longer write the list of pods.** When cosmux is installed again after an adoption, forge changes nothing and says how to go on. If you adopted with v1.9.1 or older and had a cosmux of your own, you can meet this message at the next start or stop.
- **An agent in `forge dashboard --pty` keeps its files until it has really stopped.** They were free as soon as it said that it was done, and the next task on the same file could start beside it. In a terminal of 40 lines or fewer a task can take up to 15 seconds longer for that.
- **`forge pod reload` with the path of the file** restarts the pod. It failed before.

**Good to know:**
- A `## ` inside a code block is no heading any more. A task that came from one stays, and forge names it.
- A SPEC.md without headings stays one task. Text beyond its first 500 characters now goes along too, and is taken from SPEC.md at every plan.
- If you removed cosmux and its list of pods is still there, run `forge pod adopt` once.
- With tmux 3.2a, which comes with Ubuntu 22.04, a pane that died can stay dead until the next one ends. That is tmux; newer versions do not do it.

**Update every forge that works in the same project.** An older one drops the text of a task when it writes it.

**How to upgrade:** install 1.11.0, check that `forge --version` prints it, then restart your AI tool, so that it starts the new server.

<!-- changelog:generated v1.11.0 -->
### Added
- **plan:** a task carries what the spec says under its heading (#207)

### Fixed
- **pod:** a dead pane comes back in every window, with its own command (#211)
- **pod:** without cosmux on the computer no adoption is needed (#210)
- **pod:** forge leaves the list of pods alone when another cosmux can write it (#208)
- **pod:** an adoption can be undone after sessions have ended (#209)
- **dashboard:** files stay reserved until the agent in the terminal has stopped (#202)
- **install:** install v1.10.0 by default (#206)
<!-- changelog:end -->

## [1.10.0] - 2026-12-30

**You can now run `forge plan --generate` again in a project that has a plan.** It adds only what is new. Up to v1.9.1 it added every task a second time.

**If you used `forge pod adopt` with v1.9.1 or older and have not undone it yet:** install this version first, then run `forge pod unadopt`. The old one deletes a `cosmux` of your own at `~/.local/bin/cosmux`.

**New:**
- **A second plan:** a new heading in SPEC.md becomes a new task. A task whose heading is still there stays, open or finished. When the heading names a file that its open task lacks, the task takes over the list from SPEC.md, and forge says which files it had before. A task that names those files and more keeps them all.
- **`forge task files T-001 src/a.rs docs/`** names the files of a task that is there already, in place of those it had. Without files it shows them. You no longer have to write `locked_files` by hand.

**Good to know about a second plan:**
- A renamed heading is a new task. The old one stays open, and forge names it.
- A SPEC.md without headings is one task. Its description is taken from SPEC.md at every plan, so a change you made to that text by hand goes.

**What changes for scripts:**
- **With the `openai` brain, a second `forge plan --generate` in a script adds nothing and ends with 1,** because forge cannot compare its tasks with yours. The same goes for new tasks in a plan that came from it. `--add` adds them all.
- **The drift line of `forge doctor`** now reads `judged=1 completed=3 of 5 tasks`. It was `tasks=3/5`.
- **MCP clients:** the answer of `forge_claim_task` now has a claim mark, and `forge_complete_task` takes it as the optional field `claim`. Agents read this in the descriptions of the tools. It is needed only for a task that was given back.
- **Rust library:** `FileLock`, `ForgeState` and `DriftReport` have new public fields. Code that builds them by hand has to name these.

**Fixed:**
- **A `cosmux` of your own comes back.** When you ran `forge pod adopt` and then `forge pod unadopt`, the `cosmux` you had at `~/.local/bin/cosmux` was deleted. Now it waits as `cosmux.before-forge` and `unadopt` puts it back. While forge has the pods, do not install cosmux at that place again; run `forge pod unadopt` first.
- **A late "done" no longer ends somebody else's claim.** After `forge sync --give-back`, forge refuses the report of the earlier agent. It cannot do so when forge itself runs the task again and the late report brings no claim mark, or when the task is finished already. An agent that lost its connection and its mark cannot finish a task that was given back before; give it back once more.
- **`forge start` on a subscription ends with its last task.** It waited one to three minutes more.
- **CHANGELOG.md stays whole** when `forge ship` or the dashboard is stopped in the middle of writing it.
- **The drift report says how many tasks it judged,** also in `forge_check_drift` and `forge_get_health`.

**Update every forge that works in the same project.** An older one does not look at the claim marks.

**How to upgrade:** install 1.10.0, check that `forge --version` prints it, then restart your AI tool, so that it starts the new server.

<!-- changelog:generated v1.10.0 -->
### Added
- **task:** forge task files names the files of a task that is there (#196)

### Fixed
- **plan:** a task that somebody worded anew is still known (#204)
- **mcp:** a late done does not end the claim of another session (#201)
- **pod:** a cosmux that was there comes back (#199)
- **drift:** the report says how many tasks it judged (#200)
- **ship:** a stopped write leaves CHANGELOG.md whole (#198)
- **start:** a run ends with its last task (#197)
- **plan:** a second plan adds only what is new (#195)
- **install:** install v1.9.1 by default (#194)
<!-- changelog:end -->

## [1.9.1] - 2026-12-28

**Please upgrade if you have your own `CLAUDE.md`, `AGENTS.md` or `ANTIGRAVITY.md`, or a settings file of Antigravity CLI (agy) with a comment in it.** Up to v1.9.0 `forge sync`, and `forge start` when it ends, replaced these three files, also when you had written them yourself. From this version on, what you wrote stays.

**If you miss one of your files:** when it was committed, `git log -- CLAUDE.md` shows the commits, and `git checkout <commit> -- CLAUDE.md` brings that state back. Forge kept no copy.

**Settings of agy:** `forge sync`, `forge start` and `forge dashboard --pty` read `~/.gemini/antigravity-cli/settings.json` as empty when it held a comment or was not plain JSON for another reason, and then wrote it with forge's own entry alone. This file is in your home folder, so no project's git has it. Look whether your settings are still there. Now such a file stays as it is, and forge says what to add by hand.

**What you notice:**
- **A file of your own:** forge does not touch it. Its list of tasks is in `.forge/context/`, and forge says once how to include it.
- **A file that forge made:** its part stands between the lines `<!-- forge:begin ... -->` and `<!-- forge:end -->`. Your own lines above and below stay in place.
- **Changes in forge's part, or a file from an older version:** forge first keeps the file as it was, for example as `CLAUDE.md.before-forge`, and says so. After the upgrade this happens once for each file that forge made. Forge's automatic commits leave these copies out. When you need none of them, delete them.

**Update every forge that works in the same project.** An older one still replaces these files.

**How to upgrade:** install 1.9.1, check that `forge --version` prints it, then restart your AI tool, so that it starts the new server.

<!-- changelog:generated v1.9.1 -->
### Fixed
- **sync:** what a person wrote in CLAUDE.md, AGENTS.md and agy's settings stays (#192)
- **install:** install v1.9.0 by default (#191)
<!-- changelog:end -->

## [1.9.0] - 2026-12-28

**A task now starts only when no other running task holds one of its files**, in one project on one computer. Up to 1.8.9 only a claim through MCP and `forge run --task` looked at the files, so `forge run`, `forge start` and the dashboard could put two agents on the same one.

**Before you upgrade:**
- **Scripts that use the exit code of `forge run` or `forge start` have to change.** A failed task gives 1 now, and so does one that could not start because it needs a failed one. Up to 1.8.9 that was 0. A task that was left to somebody else, an agent that claimed it through MCP or another forge, gives 3. 0 means that everything you asked for is done.
- **Update every forge that works in the same project.** An older one does not know the new check.
- **A plan you already have is not checked yet.** The check works only for tasks that name their files. The line `Files:` in SPEC.md is new in 1.9.0; tasks that the default brain made before name none, so they run without the check, as up to now. No command adds the names to an existing plan. Write them into the open tasks by hand while no forge runs there: in `.forge/tasks/T-001.json`, `"locked_files": ["src/a.rs"]`. Finished tasks stay finished. Do not run `forge plan --generate` again for this: it adds every task a second time.

**What you notice:**
- A task whose files are taken waits, and the next one may start. Forge says once what it waits for. A run that starts several at once also says how many open tasks name no files, and which: those it cannot check. Name them with a line `Files: src/a.rs` under a heading in SPEC.md.
- A second forge in the same project no longer sets the tasks of the first back to pending. After a crash, what a forge had is free for the next one as soon as the agents it left have ended.
- `forge sync --give-back <TASK>` gives a task back that an agent claimed through MCP and will not finish. A run that waits only for such a claim stops after 10 minutes.
- Closing the dashboard ends its agents. What they reported as done stays done.
- `forge ship` refuses while somebody still works on a task. The dashboard ships by itself when the last one has ended.
- The default brain measures drift: it compares the words of the completed tasks with SPEC.md and names those that do not match. Where nothing was measured, `vision_alignment` is `null` now and no longer 0. In `forge doctor`, drift is a warning at most.
- **The health score can go down although nothing in your project changed.** Drift lowers it by up to 30 points, and up to 1.8.9 the default brain always reported a drift of 0. The number is in `forge doctor`, in the MCP tool `forge_get_health` and in the dashboards that show it.
- `forge plan --generate` gives tests and documentation to the tool meant for them; it looked at the wrong text before.
- The installer tries the new forge beside the old one first. If it does not start, the old one stays.

**What it does not do:**
- It decides who may start. It does not stop a tool from writing a file that its task did not name.
- When you gave a claim back and somebody else has the task, a late report of the first agent is refused, but not when it comes from a restarted client and is the same kind of agent, or names none.
- An agent in a terminal of `forge dashboard --pty` keeps running after its task. There the files are free as soon as it signals that it is done, a moment before its prompt is back.
- Between two computers on one network drive forge cannot check anything. Where forge notices that a folder has no file locks, it says so.

**How to upgrade:** install 1.9.0, check that `forge --version` prints it, then restart your AI tool, so that it starts the new server.

Thanks to Poorab (@poorab2309) for #182, which clears an unused-variable warning on Rust 1.91.

<!-- changelog:generated v1.9.0 -->
### Added
- **core:** a task starts only when no other running task holds one of its files (#186)
- **pod:** FORGE_POD_FLEET_DIR sets the folder with pods and heartbeat scripts (#185)

### Fixed
- **core:** finished work stays finished, and a failed upgrade keeps the old forge (#189)
- **run:** the exit code says whether everything is done (#188)
- **brain:** the free brain measures drift against SPEC.md, and tests and docs go to the right tool (#187)
- **install:** check the forge just installed, and name another one that starts first (#177)
- **install:** install v1.8.9 by default (#181)

### Documentation
- **readme:** forge allow, the stable forge-ui branch, and the past run as one internal run (#183)
<!-- changelog:end -->

## [1.8.9] - 2026-12-25

**Security: please upgrade if you open projects that came from someone else.** A project carries its own tasks, settings and test script. Opening such a project in the dashboard could start them without a question. We found this ourselves. We know of no case where it was used. Details will follow in a security advisory.

- **What you notice first:** forge asks you once about each project you already have, before it runs tasks or checks there. It shows the number of open tasks and the agents with their permissions; the dashboard, which also runs the project's checks, shows those too. For projects you make with `forge init` from now on, it asks only about checks that are in the folder already.
- **What changed:** a project alone never runs its tasks or its checks. You say yes once per project, for `forge dashboard`, `forge run` and `forge start`. A setting that gives more than you allowed asks again. A changed check asks again when you open the dashboard, not with `--watch`; `forge run` and `forge start` run no checks. Forge shows old and new. Once an open dashboard has given an agent a task, it runs the checks as they then are. Your answer is kept in `~/.forge/allowed/`, not in the project. It belongs to the folder: before you put another project in the same place, take it back with `forge allow --remove`.
- **Without a terminal,** in CI for example, forge cannot ask, so a project you have not allowed runs no task and no check there. Look at the project, then allow it with `forge --project <path> allow`. `forge allow --remove` takes that back.
- **`forge dashboard --watch` starts nothing by itself.** It runs no check, and opening it resets no task. It starts no agent either, unless you add `--pty` yourself.
- **Who is affected:** `forge dashboard` from v0.3.0 to v1.8.8, `forge dashboard --watch` from v1.3.0 to v1.8.8.
- **How to upgrade:** install 1.8.9, check that `forge --version` prints it, then restart your AI tool, so that it starts the new server.

**Project files:**
- A pipe or a device in place of a project file is refused. Forge used to wait without end.
- Forge reads the first 64 KB of a project's `.env`. In a file that fits, a quote that is never closed no longer hides the key below it.
- Where forge starts TypeScript or Playwright itself, it uses the one installed in the project or in a folder above it. Without one there is no such check: forge no longer fetches it or uses a global one.
- npm checks run in the project's own folder only, so a `workspace` setting in its `.npmrc` makes them fail. They do not run at all when `.npmrc` leads to settings in another file (`userconfig`, `globalconfig`, `prefix`), or holds sections, or names in quotes or with variables. The dashboard says so. A project with a `typecheck` script then has no type check.
- Forge does not start agents in a project that holds your home folder, or is your home folder: the project could then bring its own yes.
- `forge sync` tells agy to trust a project only after you have allowed it.
- `forge dashboard --pty`: where forge asks an agent to say with a file that it is done, the file now has a new name each time. A script of yours that writes `.forge/signals/<task>.complete` no longer ends a task.
- The check for links that lead out of the project skips `.forge/worktrees/`, so a Python environment there no longer stops forge, unless another link below `.forge/` leads to it. What cannot be read is now named as such.
- In a project, `forge doctor` no longer lets git fetch what is missing, and it no longer compares versions of files below `.forge/`.
- `forge --project . mcp` now ties the server to that project. Leave the flag out if you want `forge_set_project` to switch.

**`forge pod`:**
- Sessions are found by their exact name: `forge pod stop pl` no longer ends `plain`. Names with `$`, `%`, `;` or outer spaces work.
- Panes restart in the folder they started in. Start a pod from an older version once again, so that tmux knows the folder.
- A hook that cannot be set, read or removed is reported, and `forge pod preflight` reports a pod file that declares another pod. A pod name may no longer hold a line break or another control character.
- A bare name such as `forge pod start work` finds your own pod first, then a file with that name in the folder you are in. It was the other way round.
- A pane template behind a link still loads. Forge names the real file.

<!-- changelog:generated v1.8.9 -->
### Fixed
- **install:** install v1.8.8 by default (#174)

### Documentation
- **readme:** quickstart pins forge-ui v3.5.18 (#178)
- say what file locking does, and no more (#175)
<!-- changelog:end -->

## [1.8.8] - 2026-12-24

**Security: please upgrade if you open projects that came from someone else.** Forge used to load a project's `.env` file whole. We found this ourselves. We know of no case where it was used. Details will follow in a security advisory.

- **What could happen:** a `.env` in a project you got from someone else could change forge's own settings, point forge at another project on your machine, or make a program that forge starts run code from that project. An ordinary forge command in that folder was enough, and so was an AI tool that starts `forge mcp` there.
- **What changed:** from a project's `.env`, forge now reads only `OPENAI_API_KEY`, and uses it only for its own requests to OpenAI. It ignores the rest and says so, by name where a name is safe to show.
- **Who is affected:** anyone who runs forge in a project that came from someone else. All versions up to 1.8.7.
- **How to upgrade:** install 1.8.8, check that `forge --version` prints it, then restart your AI tool, so that it starts the new server.

**Changed behavior:**
- Other settings in a project's `.env` no longer reach forge or the tools it starts. Put them in your shell. Settings for the tools that forge starts can also go in your own `~/.forge/.env`, which still loads whole.
- Codex and the other tools that forge starts no longer get the OpenAI key from a project's `.env`.
- Your own key now wins over the project's: first the shell, then `~/.forge/.env`, then the project's file. Forge says so when it uses the project's key.
- Forge reads only the `.env` in the project folder itself, not one in a folder above it. If that file is a link out of the project, forge names the real file.

**What forge still runs from a project, by design:** when you run `forge run`, `forge start` or the dashboard, forge hands the project's tasks to your agents, with the permissions stored in the project's `.forge/state.json`. Look at `agent_permissions` in that file first: `yolo` lets an agent act without asking you, and `dashboard_mode` set to `pty` does the same for every agent in the dashboard. The dashboard also runs the project's own tests and checks, and commits run the project's git hooks. Do this only in projects you trust.

<!-- changelog:generated v1.8.8 -->
<!-- changelog:end -->

## [1.8.7] - 2026-12-24

**Security: please upgrade if you open projects that came from someone else.** We found these points ourselves while we checked the fix in 1.8.6. We know of no case where they were used. Details will follow in a security advisory.

- **Project files behind links:** forge opens some files in a project by itself, such as `SPEC.md`, `README.md`, `package.json` and `CHANGELOG.md`, and `forge sync` writes `CLAUDE.md`, `AGENTS.md` and `ANTIGRAVITY.md`. If one of these is a link that leads out of the project, forge no longer reads or writes it. Before, such a link could make forge read a file outside the project, and pass it to the model you configured, or overwrite one when you ran `forge sync` or `forge ship`.
- **Pod names:** a pod or tmux session name with spaces, quotes or other special characters now reaches forge's recovery hook as it is. The hook's log file always stays in `/tmp`. Before, parts of such a name could be run as a command.
- **Who should upgrade:** anyone who runs forge in a project that came from someone else, or uses `forge pod` with a pod file that came from someone else.
- **How to upgrade:** install 1.8.7, check that `forge --version` prints it, then restart your AI tool, so that it starts the new server.

**Changed behavior:** `forge sync` and `forge ship` stop with a message that names the file, before they change anything, when a file they would write is a link out of the project. `forge plan --generate` stops when it finds such a `SPEC.md`; name the file with `--spec` if you want it read. Other such files are skipped with a note. Links that stay inside the project work as before.

<!-- changelog:generated v1.8.7 -->
### Fixed
- **install:** install v1.8.6 by default (#171)
<!-- changelog:end -->

## [1.8.6] - 2026-12-24

**Security: please upgrade.** Versions up to and including 1.8.5 are affected. Details will follow in advisory GHSA-hcc8-p758-cqxm.

- **Who is affected:** anyone who runs `forge mcp`, and anyone who runs forge in a project whose `.forge/` folder came from someone else.
- **What could happen:** A crafted tool call could read knowledge entries and tasks of another Forge project on the same machine, and copy such a task into the current project. A crafted `.forge/` folder could make forge read or write files outside the project.
- **How to upgrade:** install 1.8.6, check that `forge --version` prints it, then restart your AI tool, so that it starts the new server.

**Changed behavior:** forge now refuses a task, finding or knowledge id, or a knowledge category, that leads out of its folder. It also refuses to work in a project whose `.forge/` folder is, or contains, a link that leads out of the project. The message names the link. If you made such a link on purpose, use `--project` with the project it belongs to.

To pin an MCP server to one project, give `--project` a full path or set `FORGE_PROJECT_ROOT`.

Reported privately by two outside researchers. We will name them here once they tell us how they want to be credited.

Thanks to Jeetu SK (@JeetuSK0808) for #157 and #158, which clear the last clippy findings in the test code. With those gone, CI now runs clippy on the tests as well (#159). That makes four merged pull requests from Jeetu.

<!-- changelog:generated v1.8.6 -->
### Fixed
- **install:** install v1.8.5 by default (#156)

### Documentation
- **readme:** quickstart pins forge-ui v3.5.14 (#168)
- contributor lint command matches CI (--all-targets) (#164)
- **readme:** quickstart pins forge-ui v3.5.13 (#165)
<!-- changelog:end -->

## [1.8.5] - 2026-12-15

Thanks to Jeetu SK (@JeetuSK0808) for two fixes in this release. #152 stops the quality gates from crashing when long test output is cut in the middle of a multi-byte character, such as a test runner's check mark. #153 clears the clippy findings in the TUI tests.

Building from source now needs Rust 1.91 or newer (`rust-version` in `Cargo.toml`, #154). The prebuilt binaries are unaffected.

<!-- changelog:generated v1.8.5 -->
### Fixed
- **cargo:** declare the minimum Rust version (1.91) (#154)
- cut truncated output on a character boundary (#152)
- **install:** install v1.8.4 by default (#151)
<!-- changelog:end -->

## [1.8.4] - 2026-12-08

**Security:** serde_json 1.0.157 fixes RUSTSEC-2026-0650 (parsing a JSON value from untrusted input can overflow the stack; forge parses JSON from MCP stdin) and RUSTSEC-2026-0649 (deserializing `RawValue` from a map skips JSON validation). Releases up to 1.8.3 ship an affected serde_json; upgrade.

<!-- changelog:generated v1.8.4 -->
### Fixed
- **deps:** serde_json 1.0.157 (RUSTSEC-2026-0649, RUSTSEC-2026-0650) (#149)
- **install:** install v1.8.3 by default (#142)

### Documentation
- **readme:** quickstart pins forge-ui v3.5.12 (#148)
- server.json names Codex CLI and agy as task runners; Glama badge (#144)
- **readme:** quickstart pins forge-ui v3.5.11 (#143)
<!-- changelog:end -->

## [1.8.3] - 2026-12-01

**Fixed:** headless `forge run` now makes the per-task auto-commit it announces (#139). The commit used `--allow-empty=false`, which git rejects, and the failure was silent, so no commit was made. Affected v1.7.1 to v1.8.2.

<!-- changelog:generated v1.8.3 -->
### Fixed
- **run:** headless auto-commit actually commits (drop --allow-empty=false) (#140)
- **install:** install v1.8.2 by default (#128)

### Documentation
- contributor readiness: DCO sign-off instead of the CLA, AI-assisted contributions, first-PR path (#131)
- **readme:** quickstart pins forge-ui v3.5.10 (#130)
<!-- changelog:end -->

## [1.8.2] - 2026-11-30

**Licence:** forge-orchestrator 1.8.2 and later are released under the Apache License 2.0 (`LICENSE.md`, with `NOTICE`). 1.8.1 and earlier keep the licence they shipped with, FSL-1.1-ALv2.

<!-- changelog:generated v1.8.2 -->
### Fixed
- **deps:** bump url, anyhow, rustix, tokio (RUSTSEC-2026-0592) (#122)
- **install:** install v1.8.1 by default (#118)

### Documentation
- **readme:** quickstart pins forge-ui v3.5.9 (#126)
- **readme:** surface NXTG-Forge UI preview and pinned v3.5.8 quickstart (#120)
<!-- changelog:end -->

## [1.8.1] - 2026-11-21

<!-- changelog:generated v1.8.1 -->
### Fixed
- **deps:** bump quinn-udp 0.5.14 to 0.5.16 (RUSTSEC-2026-0538) (#116)
- **security:** pin workflow actions to SHAs, attest release archives, fail closed on a missing checksum (#107)
- update companion plugin on re-run instead of skipping it (#106)
- **sync:** release orphaned locks for completed and failed tasks (#100)
- **install:** report existing state when install.sh re-runs (#101)
- **cargo:** keywords name antigravity, not gemini (#96)
- **install:** install v1.8.0 by default (#90)

### Documentation
- remove internal fleet context from the public repo (#115)
- **changelog:** list #100 and #101 under Unreleased (#104)
- release step 3 publishes through release.yml, not a manual cargo publish (#98)
- README and HUMAN-GUIDE name v1.8.0, with the docs.rs link and badge (#95)
<!-- changelog:end -->

## [1.8.0] - 2026-11-05

<!-- changelog:generated v1.8.0 -->
### Added
- runnable examples: task board, knowledge capture, MCP stdio client (#88)
- forge_orchestrator library crate with a documented .forge/ state API (#85)

### Fixed
- **ci:** the stale bot never marks an outside author's issue or PR stale (#83)
- **ci:** drift check names itself to crates.io; an empty registry read fails the step (#75)
- **deps:** rustls-webpki 0.103.16 and webpki-roots 1.0.11 (RUSTSEC-2026-0381, -0382) (#82)
- **install:** install v1.7.1 by default, not releases/latest (FREEZE, DIRECTIVE-NXTG-20261015-08) (#72)

### Documentation
- README and HUMAN-GUIDE true to v1.7.1 (DIRECTIVE-NXTG-20261105-01) (#76)
<!-- changelog:end -->

## [1.7.1] - 2026-10-15

### Added
- `install.sh` adds forge's MCP tools to Claude Code when the `claude` CLI is on PATH, only through
  that CLI: `claude plugin marketplace add nxtg-ai/forge-plugin`, `claude plugin marketplace update
  nxtg-forge`, `claude plugin update nxtg-forge@nxtg-forge` (only if installed, so an older copy
  stops registering its own orchestrator-mcp), then `claude plugin install
  nxtg-forge-orchestrator@nxtg-forge`. It prints one line per change. Without `claude`, or if any
  step fails, it prints those commands and still exits 0. Opt out with `FORGE_NO_CLAUDE_PLUGIN=1`.
- README: how to register the orchestrator's MCP server with Codex CLI (`codex mcp add forge --
  forge mcp`, optionally `--env FORGE_PROJECT_ROOT=...`). Checked with codex-cli 0.162.1: `codex mcp
  list` shows it enabled over stdio and the server lists its 12 tools. A tool call from inside a
  Codex session is not measured yet (build B1).
- CI check `.github/scripts/check-agy-naming.sh`: current docs and `forge --help` must not say
  "Gemini CLI" or show the retired install/login flow; history is allowed only in README's Past
  Result section and in dated docs that open with a successor note. Red controls:
  `tests/agy/red-controls.sh`.

### Changed
- Stage: alpha (STAGE `maturity: alpha`). `forge --version` and the MCP
  health tool report `stage: alpha` (the v1.7.0 release binaries still print `(stage: public
  preview)`; 1.7.1 is the first release that prints `stage: alpha`); the README states the ruled alpha text. check-stage requires
  that text byte for byte on README line 9 and rejects any leftover pre-alpha wording; its red
  controls run in CI (`tests/stage/red-controls.sh`). The MCP Registry description now scopes the
  alpha to the Claude Code MCP server that run 7 tested; Codex and Gemini runners are outside it.
- The repo no longer tracks internal governance files (`.asif/`, now in `.gitignore`), and no
  tracked file names a private machine address or a `/home/<user>` path. Tests that used a home
  path now build it with `expand_path("~/...")`, the same call the code uses; no behaviour change.
- The third CLI is named Antigravity CLI (`agy`) wherever users see it:
  README, `forge --help`, the crate description, HUMAN-GUIDE (the retired `gemini login` / npm
  install flow is gone), positioning, the TUI pane label, `forge init` / `forge start` messages,
  config-key help and the MCP `agent` descriptions. The agent id stays `gemini` in task files,
  config keys and MCP arguments, so existing projects keep working. Dated docs get a successor note.
- `forge sync` reports `ANTIGRAVITY.md updated`, the file the agy adapter writes (it said `GEMINI.md`).
- The rule-based brain's drift message now says drift needs the `openai` brain; it named `claude`
  and `gemini` brains, which do not exist. README and positioning say the default brain does not
  score drift.

### Removed
- The `email` field of the one CLA signature in `.github/cla-signatures.json`. The CLA action
  matches signatures by numeric GitHub `id`, which stays, and v2.6.1 writes no email for a new
  signature, so the workflow is unchanged.

### Fixed

- **Codex dispatch works on codex-cli 0.162.1**. That release rejects
  `--full-auto` ("unexpected argument"), which every Forge release up to 1.7.0 passed, so Forge's
  unattended Codex tasks (`permissions = yolo`, and every dashboard pane) failed to start. They now
  pass `--sandbox workspace-write`, so the model's shell commands may write only inside the
  project, and define the `forge` MCP server inline (this forge binary, `forge mcp`, in the project)
  with `default_tools_approval_mode = "approve"`, so Codex can call Forge's own tools; without it
  `codex exec` fails them ("MCP tool call requires approval, but approval policy is never"). Other
  MCP servers keep their own settings. `--dangerously-bypass-approvals-and-sandbox` is not used.
  The prompt follows `--`, so a prompt that starts with '-' can never be read as a flag.
  New CI job `tests/codex/argv-check.sh` runs the adapter's real argv through codex-cli 0.162.1 in a
  `--network none` container against a local mock model: every flag must parse, and a
  `forge_get_knowledge` call must complete. Red controls (`tests/codex/red-controls.sh`): the old
  `--full-auto` argv, a missing approve setting, and an unknown flag each fail it.

## [1.7.0] - 2026-10-14

### Added
- MCP tool `forge_create_task`: creates exactly one pending task from a `title` and `description`
  and returns its `task_id`, which `forge_claim_task` and `forge_complete_task` accept. A task can now
  be created, claimed and completed through MCP alone. Ids are reserved with an exclusive file
  create, so concurrent MCP servers never share an id or overwrite a task. The tool is appended to
  `tools/list`, so existing tools keep their positions (12 tools) (#58).
- Release pipeline: every packaged binary (Linux x86_64/aarch64, macOS x86_64/aarch64, Windows) runs
  on a native runner and must print `forge <version> (stage: <label from STAGE>)` before the GitHub
  release is created; Create Release now also waits for CI. A `release-smoke` workflow re-runs
  the published assets of any tag and `brew install` + `brew test` on both macOS architectures (#54).

### Changed
- Creating a task never overwrites an existing one: `TaskManager::create_task` reserves the id with
  an exclusive create and fails if it is taken (the plan generator, the dashboard and MCP all
  create through it). `update_task` is the only path that overwrites. Task `.json` and `.md` files
  are written through a temp file and a rename, so readers never see a partly written task (#58).

### Fixed
- `forge dashboard` shell pane on native Windows: with `SHELL` unset it opens `%COMSPEC%` (else
  `cmd.exe`) instead of `/bin/bash`, which does not exist there (#57).

### Security
- rustls 0.23.46 (RUSTSEC-2026-0346, -0347, -0348, -0349) (#55).
- Workflows pass dispatch inputs and manifest-derived values to the shell only through `env:`,
  validated; `release-protocol-check` parses manifests as TOML (#54, #56).

## [1.6.4] - 2026-10-13

### Changed
- Release stage on two axes: the root `STAGE` file records `distribution: public` and
  `maturity: pre-alpha` (the same format as forge-plugin), and the label is derived from them.
  Forge is a **Public preview**: public, below alpha. `forge --version` prints
  `(stage: public preview)`, `forge_get_health` returns `"stage": "public preview"`, and the README,
  CHANGELOG and `server.json` say the same. CI fails if any of them disagrees with `STAGE`. Forge was
  mislabelled `internal` before (#49).
- README, `server.json` (MCP Registry) and the crates.io description state today's tool support:
  Claude Code, with Codex CLI as a task runner; Gemini CLI support is in development (build B1,
  target 2026-10-27). Since v1.6.1 the "gemini" adapter drives Antigravity `agy`. The README's
  Stargate result is labelled as a pre-1.6.1 run (#50).
- `build.rs` accepts any maturity under `distribution: internal`; the label stays `internal` (#50).

### Fixed
- README: the forge-ui install line now runs `cd forge-ui` before `npm install`.

## [1.6.3] - 2026-10-13

### Added
- `forge_get_tasks` returns each task's outcome: `result_summary` (as passed to
  `forge_complete_task`), `completed_by` (the completing agent), `completed_by_source` (`explicit`,
  `engine` or `claimer`: whether the agent was stated, ran under forge's own engine, or was inferred
  from the claim) and `completed_at`. The task's `.forge/tasks/T-xxx.md` gains an "Outcome"
  section. `forge_complete_task` takes an optional `agent` (defaults to the agent that claimed the
  task; `any` and non-string values are refused, as is a non-string `result_summary`), and the `task_completed` event now names that
  agent instead of `null`. A repeat completion overwrites only what it states, so completing a task
  again without a summary keeps the stored one. `forge run`, `forge start` and the dashboard record
  the agent they ran. Task files written before this version load unchanged.

### Fixed
- `install.sh` had CRLF line endings since it was added, so `curl … | sh` failed with
  `set: Illegal option -` on Linux and macOS. It is now LF, enforced by `.gitattributes` and a CI
  check, and is the single source of the script served at `https://forge.nxtg.ai/install.sh`
  (byte-identical; a daily job opens an issue on drift).
- The Windows `.sha256` release asset is written with an LF line ending, so `sha256sum -c` works.
- Release notes point to the canonical installer, `https://forge.nxtg.ai/install.sh`.
- `install.sh` finds the latest release from the `github.com/.../releases/latest` redirect instead of
  `api.github.com`, whose unauthenticated limit (60/hour per IP) made installs fail on shared IPs.
- `install.sh` puts forge on `PATH` for new shells: it adds one guarded, idempotent line to
  `~/.profile`, `~/.bashrc` and `~/.zshenv` (opt out with `FORGE_NO_MODIFY_PATH=1`). Before, forge
  landed in `~/.local/bin`, off `PATH` in fresh login and non-login shells, so the plugin's
  `orchestrator-mcp` (`command -v forge`) could not find it (#44).

## [1.6.2] - 2026-10-07

### Added
- Release stage from one constant: the root `STAGE` file (`internal`) is read at build time.
  `forge --version` prints `forge 1.6.2 (stage: internal)`, and the MCP `forge_get_health` tool
  returns `"version"` and `"stage"`. CI fails if any stage surface disagrees with `STAGE` (#36).

### Fixed
- `Cargo.lock` now matches the crate version. v1.6.1 shipped with a 1.6.0 lock, which kept the
  Windows `cargo build --locked` check red on `main` (#31).
- README license badge said MIT; the license is FSL-1.1-ALv2 (`LICENSE.md`). The same claim was
  corrected in `docs/HUMAN-GUIDE.md` and `SPEC.md` (#31).
- MCP Registry publishing failed for v1.6.1: `server.json` still declared 1.6.0, and the publish
  ran before release assets existed. `server.json` is now stamped from the release at publish
  time, and publishing runs after the release assets are uploaded (#33).
- CLA check failed for every PR by the repo owner: the signature entry had no numeric GitHub id,
  which the CLA action matches on. Bots are now allowlisted (#33).
- The PR Summary check failed with `401 Bad credentials`; it now uses the workflow token (#35).

### Security
- `quinn-proto` 0.11.14 → 0.11.19 (RUSTSEC-2026-0185) and `rustls` 0.23.36 → 0.23.45
  (RUSTSEC-2026-0285), lockfile only. `cargo audit` reports 0 vulnerabilities (#35).

### Changed
- CI and release builds run with `--locked` on every OS, so lock drift fails before a release (#31, #33).
- Releases include `forge-mcp-server-{linux-x86_64,macos-aarch64,windows-x86_64}` assets
  (byte copies of the platform archives) for the MCP Registry (#33).
- The crate never packages the local `mcp-publisher` binary (`Cargo.toml` `exclude`) (#34).
- `main` is PR-only with 15 required checks and no admin bypass (#35).

## [1.6.1] - 2026-08-09

### Changed — Antigravity (`agy`) replaces retired Gemini CLI

- **Google agent transport migrated to Antigravity CLI (`agy`)** — the Gemini CLI is retired
  (`IneligibleTierError`); all Google-transport invocations now use `agy v1.1.9+`.
- Headless: `agy --print "<prompt>"` (was `gemini -p`).
- PTY/Stargate: `agy --dangerously-skip-permissions` (was `gemini --yolo --sandbox=false`).
- PTY ready pattern updated to `"? for shortcuts"` (empirically verified: disappears to
  `"esc to cancel"` during generation, reappears on completion).
- `render_config()` now writes `ANTIGRAVITY.md` (agy does not auto-load project markdown;
  file is for human reference) and pre-populates `~/.gemini/antigravity-cli/settings.json`
  `trustedWorkspaces` so the PTY session skips the folder-trust dialog.
- Detection (`forge init`) now probes `agy` — a missing binary produces `exit 127: agy: command
  not found`; the old `gemini` binary is never silently fallback-invoked.
- `AgentType::Gemini` and all config keys (`gemini.auth`, `gemini.permissions`) unchanged.
- 13 new tests (command construction, PTY contract, ready pattern, trust setup).

## [1.6.0] - 2026-07-19

> **Platform note**: `forge pod` is Unix-only (tmux + `flock(2)`); the Windows binary is built
> without it (`#[cfg(unix)]`-gated) and `forge pod` there exits 2 with a message. Every other
> subcommand ships on all five targets.

### Added — `forge pod` (W2-A, cosmux consolidation, rides the v1.6.0 train)

- **`forge pod`** — declarative tmux pod management vendored from cosmux v0.4.2, operating on the
  **same store and pod locations in place** (`~/.cosmux/state.json`, `~/.config/cosmux/templates/`,
  the legacy search order). 11 public verbs (`start`/`stop`/`list`/`validate`/`show`/`state`
  (alias `hud`)/`ps`/`gc`/`reload`/`completions`/`preflight`) + 2 hidden recovery verbs. Full
  parity matrix in `docs/pod-parity-matrix.md`, verified against the 14 live fleet pod shapes.
- **`.forge/` synergy** — a pod pane may declare a `task:` binding so dead-pane recovery re-claims
  the forge task and appends a `PaneRecovered` event; the first real consumer of RFC-0001's
  `#[serde(other)]` forward-compat sink.
- **`forge pod adopt` / `unadopt` / `adopt --repair` / `adopt --abort`** + standalone
  `scripts/forge-pod-unadopt.sh` — the §1.5 migration protocol: a single-writer cutover guarded by
  a transition journal (`~/.local/state/forge/pod-adoption.json`) whose terminal `adopted` state is
  the sole production-write authority. One `flock(2)` advisory lock (the same file + primitive the
  binary uses) serializes all journal read-modify-write; the standalone rollback restores hooks,
  removes the shim, and clears the journal using only a portable file lock (`flock(1)` where present,
  else a `perl` `flock(2)` re-exec — macOS ships no `flock(1)`), `rm`, `tmux`, `python3` (all journal
  parsing/validation/mutation goes through one JSON parser — no grep/sed/awk shortcuts).
- Test-isolation seams (`FORGE_POD_STATE_DIR`, `FORGE_POD_TMUX_SOCKET`, `FORGE_POD_JOURNAL_DIR`,
  `FORGE_POD_SHIM_PATH`) default to their live locations, so production is byte-identical to cosmux;
  the live `~/.cosmux/state.json` is untouched by the entire test suite.

### Added — fleet ctx% budget HUD (W2-C, rides the v1.6.0 train)

- **`forge status --budget [--json] [--all]`** — a fleet-wide context-budget HUD reading each agent
  pane's context gauge from the **last few raw lines of its statusline** (read-only; never
  scrollback, never the whole pane; only the normalized percent is kept). An adapter claims a reading
  only when the tool's **exact statusline signature** matches — the co-occurring patterns a real
  statusline has and no log line can forge. Claude requires all three on one line: `ctx:NN%`, a
  sibling `5h:NN%`/`7d:NN%` gauge (`%` mandatory), and a whole-bracket versioned model token (model
  words, a space, then a version number: `[Opus 4.8:high]`, `[Fable 5]`); Codex: the `gpt-*` model
  token + middle-dot separators + both the `Context …% left` and `weekly …% left` gauges. A bare
  gauge phrase (`Context 5% left`, a `ctx:42%` in a log line, `[INFO] [priority:high] ctx:42%`,
  `[worker5] ctx:42% 5h:3`) matches none of that and is `n/a` by construction. Values: Claude
  `ctx:NN%` (used), Codex `Context NN% left` (`100 - left`), other tools `n/a`. Bands follow the
  token-budget canon:
  `<30 OK · ≥30 PREP · ≥50 COMPACT · ≥80 STOP · ≥90 EMERGENCY`. A CLI verb, not a new MCP tool — the
  tool count stays at 11.
- **Dashboard fleet strip** — a one-line ctx% strip in the TUI dashboard, toggled with `b`, off by
  default (the default layout is unchanged), refreshed on a 10s throttle only while shown.

### Fixed — per-invocation MCP project binding (DIRECTIVE-16)

- **`forge mcp` now honors `FORGE_PROJECT_ROOT`** as an authoritative per-connection project binding
  (it was previously read nowhere, so the plugin's `.mcp.json` binding contract was silently
  dropped). A server started with an explicit `--project` or `FORGE_PROJECT_ROOT` **refuses**
  `forge_set_project`, so one consumer's global switch can no longer repoint another consumer's
  health/state; an unbound server still switches, preserving single-project UX. Fixes cross-product
  contamination where a running consumer's project leaked into a differently-bound one.

### Added — `forge doctor` (W2-B phase 1, rides the v1.6.0 train)

- **`forge doctor`** — aggregates quality health, release debt, and drift into one fail-closed
  verdict. `FAIL` always exits 1; `--strict` escalates `WARN` to 1; `--json` emits the report
  under schema `forge.doctor.report.v1`. No new MCP tools (the count stays at 11) and no new
  runtime dependencies.
- **Release-debt evaluator** (`core::release_debt`) — commits-since-tag, tag↔manifest drift,
  **lockfile agreement** (`Cargo.toml`↔`Cargo.lock`, `package.json`↔`package-lock.json`), and
  **multi-surface agreement** across every file in a repo that declares a version. Checking a
  single manifest reports an internally inconsistent repo as healthy; this compares them all.
- **`forge ship` release preflight** — a `FAIL`-level release-debt verdict now blocks the ship;
  `WARN` is surfaced and allowed, since shipping is often what discharges that debt.

### Changed

- A **critical** governance finding now fails the doctor's quality dimension regardless of the
  numeric health score. The 5-dimension score is an average, so a critical defect could sit under
  a comfortable 80/100 and pass unnoticed.
- The doctor's drift dimension reports **SKIP** rather than OK when the configured brain cannot
  measure drift. The rule-based brain returns a neutral `0.0` that is indistinguishable from
  "genuinely aligned"; reporting it as a pass manufactured a green.

## [1.5.2] - 2026-07-18

Release-discipline catch-up: two fixes shipped to `main` on 2026-05-05 were never cut into a release.
No new MCP tools (the tool count stays at 11). 378 tests green.

### Fixed

- **Silent error swallows in the MCP tool layer** (`src/mcp/tools.rs`) — 8 `let _ = …` discards of
  `event_logger.log()`, `state_mgr.unlock_files()`, and `state_mgr.refresh_task_summary()` results now
  log to stderr on failure instead of dropping the error. A failed audit-log write or lock release is no
  longer invisible. CRUCIBLE Gate 5 remediation, 57-day backlog closed. (`76d790f`)

### Added

- **`scripts/nexus-health-guard.sh`** — change-detection gate and kill-switch for `ScheduleWakeup`
  health-check loops, preventing unbounded self-rescheduling. Shipped in the same commit as the
  Gate 5 fix above. (`76d790f`)
- **`docs/rfc/0001-forge-artifact-schema-versioning.md`** — PROPOSAL (no code change) for a semver
  schema-version handshake on `.forge/state.json` and `.forge/events.jsonl`, with the consumer
  compatibility rule for forge-ui and forge-plugin, and a position on the `forge_get_health` MCP name
  collision. Closes deep-dive gaps G-05 and G-04 at the design level; implementation is a later wave.

## [1.5.1] - 2026-05-05

### Security & Dependencies

- **RUSTSEC-2026-0097 fixed** — `rand` 0.9.2 → 0.9.3 (unsoundness when a custom logger calls `rand::rng()`). PR #21.
- **ratatui** 0.29 → 0.30 — drops `paste` (RUSTSEC-2024-0436) and `lru` (RUSTSEC-2026-0002) transitive dependencies. Clears two YELLOW CI advisories. PR #19.
- **CI audit** — `RUSTSEC-2025-0119` (`number_prefix` unmaintained, upstream-blocked on indicatif) permanently ignored with 90-day re-evaluation date (2026-08-03). PR #20.

### Documentation

- **Canonical positioning** — README hero section rewritten with multi-tool orchestration framing. `Cargo.toml` description updated. `docs/canonical-positioning.md` added. PR #16.

## [1.4.1] - 2026-03-16

### Tier 2 Observability

- **Debug/trace mode** — `tracing` + `tracing-subscriber` + `tracing-appender`. Zero overhead when `RUST_LOG` unset. When set, writes to `.forge/debug.log`. `debug!()` spans at PTY spawn, task completion, event write, MCP dispatch.
- **`forge_get_events` MCP tool** — 11th tool. Parameters: `count` (default 50), optional `task_id` filter, optional `event_type` filter. Returns structured JSON with `duration_ms`/`exit_code` fields.
- **Knowledge auto-capture** — Confirmed working from v1.4.0 (no additional changes needed).

## [1.4.0] - 2026-03-15

### Observability & Logging (P1 — Launch Readiness)

Addresses dogfood findings: skeletal logging, missing task outputs, empty knowledge directories, stale state.json during dashboard runs. Implements all 4 Tier 1 items from the observability brief.

### Added

- **Full agent output capture** (`app.rs`) — PTY mode: `pty_session.snapshot()` flushes vt100 buffer to `.forge/results/{task_id}.txt` on every task completion/failure. Piped mode: `agent_outputs` buffer written to same path. All task outputs now persisted to disk.
- **Structured event fields** (`event.rs`) — `duration_ms: Option<u64>` and `exit_code: Option<i32>` as first-class fields on `ForgeEvent`. Task duration tracked from dispatch to completion using `Instant::now()`.
- **Real-time phase tracking** (`state.rs`, `app.rs`) — `current_phase: Option<String>` added to `ForgeState`. State.json updated at every Build→Verify→Complete phase transition.
- **Cross-agent verification** (`task.rs`, `app.rs`) — `verified_by: Option<AgentType>` and `verified_at: Option<DateTime<Utc>>` fields on `Task`. Auto-populated when V-xxx verify tasks complete, linking verification agent to parent build task.
- **Rich event logging** (`app.rs`) — PTY result capture and knowledge auto-extraction on task completion.

### Changed

- Stargate Auto-Approve Contract documented in CLAUDE.md — all 3 adapters (Claude, Codex, Gemini) now marked as having unconditional auto-approve.

## [1.3.2] - 2026-03-14

### Codex PTY Crash Fix (P0)

Resolves Codex CLI crashing immediately (exit 1) when spawned inside Forge Stargate dashboard PTY panes. Claude PTY was unaffected.

### Fixed

- **Codex PTY launch mode** (`codex.rs`) — Use `codex exec --full-auto --skip-git-repo-check "prompt"` instead of bare `codex`. Root cause: Codex's `resolve_prompt()` calls `exit(1)` when `stdin.is_terminal() == true` with no prompt argument. Passing prompt as CLI arg bypasses all 8 of Codex's validation gates.
- **`--no-alt-screen` flag** (`codex.rs`) — Prevents rendering conflicts in nested terminal contexts (ratatui TUI → vt100 → Codex TUI). This flag exists specifically for embedded/multiplexer contexts.
- **Environment variable leak** (`app.rs`) — Both PTY spawn paths now call `env_remove()` for vars adapters explicitly removed. Previously, `None` values from `get_envs()` were silently skipped, meaning API keys (e.g., `OPENAI_API_KEY` in subscription mode) leaked into PTY processes.
- **Exit code masking** (`pty_session.rs`) — Preserve real exit codes via `status.exit_code()` instead of `if success { 0 } else { 1 }`. Exit codes 127, 2, 126 etc. now visible for debugging.
- **PTY crash output capture** (`app.rs`) — When a PTY process exits with failure, last visible output from vt100 parser is captured and logged as an event before cleanup.

### Dependencies

- Bump quinn-proto from 0.11.13 to 0.11.14

## [1.3.1] - 2026-03-09

### Fixed

- **CI formatting** — Apply `cargo fmt` to state.rs and governance.rs test code (formatting drift from CRUCIBLE mutation testing remediation).
- **README walkthrough** — Added guided Quick Demo section for new users.

## [1.3.0] - 2026-03-08

### The Stargate Era

Forge 1.3 ships the three headline features from the v1.3.0 roadmap: **Stargate** embeds full interactive PTY agent panes directly in the dashboard (no more watching text scroll — you see Claude's actual TUI), **Builder Mode** gives agents the ability to signal their own completion via signal files, and **Quality Gates** (DX-052) introduces an 8-check automated gate engine with A–F letter grading and an optional Playwright smoke gate. Three-Tier Validation (DX-051) extends the T→V→U lifecycle to include human UAT as a first-class phase. Subscription safety rails (DX-033–038) add pacing, rate-limit detection, exponential backoff, provider rotation, quota monitoring, and risk warnings. The test suite grew from 200 to 362 with a full CRUCIBLE Gate 6 mutation audit (governance.rs 88.1%, state.rs 100%).

### Added

- **DX-024 Stargate — Embedded Interactive PTY Agent Panes** — `forge dashboard` now spawns Claude, Codex, and Gemini in native PTY sessions inside the dashboard. Each agent pane is a full interactive terminal, not a pipe. Agents see their own TUI (Claude's interactive mode, Codex's REPL, Gemini's interface). Keyboard input routes to the focused pane.
- **vt100 terminal emulator** — replaced the bespoke `AnsiLineCollector` with the `vt100` crate for correct full-screen terminal emulation inside PTY panes. Cursor positioning, scrolling, alternate-screen buffers, and ANSI sequences all render correctly.
- **Adaptive ready-pattern detection + PTY resize** — PTY panes detect when an agent's TUI is ready to receive input via configurable ready-pattern polling (200ms, 300ms grace). Panes resize automatically on expand/collapse.
- **Full TUI mode for Codex and Gemini** — Codex and Gemini now launch their native TUIs inside Stargate panes (not just Claude). All three agents supported in interactive PTY mode.
- **DX-050 Builder Mode** — agents signal task completion by writing a signal file (`.forge/signals/T-xxx.complete`). Dashboard detects the file and transitions the task without polling the process. Adds idle TUI spawn and color-coded pane headers per agent type.
- **`c` key cycles agent assignment** — on the task board, pressing `c` cycles the selected task's agent assignment (Claude → Codex → Gemini → Claude). Reassign without leaving the dashboard.
- **DX-051 Three-Tier Validation — T→V→U pipeline** — Human UAT (`forge uat`) is now a first-class phase. After BUILD→VERIFY completes, dashboard auto-transitions to UAT phase. `forge uat` launch auto-generates U-xxx acceptance tasks from completed build tasks.
- **DX-052 Quality Gates — 8-check automated gate engine** — `forge verify` runs 8 quality gates: TypeScript compilation, test coverage, lint, security audit, dependency freshness, documentation, commit hygiene, build size. Each gate produces an A–F letter grade with configurable thresholds. Gate results feed into the governance health score.
- **DX-052 Quality Gates — Playwright smoke gate** — optional ninth gate runs a Playwright headless browser check against the project's UI. Catches rendering regressions invisible to unit tests.
- **DX-033/034/035/036 — Subscription safety rails** — four new protections for Pro/Max subscription users: token-bucket pacing (prevents burst), rate-limit detection (429 → automatic backoff), exponential backoff with jitter (10s→30s→60s→120s, max 5 retries), and provider rotation (fails over Claude→Codex→Gemini on sustained errors). All four ported to TUI dashboard mode.
- **DX-037 Quota monitoring** — dashboard header shows remaining quota estimate. Warning triggered at configurable threshold.
- **DX-038 Subscription risk warning** — banner fires when Codex is running in subscription mode with active tasks that could exhaust quota. Lets the operator intervene before hitting the cap.
- **CRUCIBLE Gate 6 remediation** — full mutation testing audit (cargo-mutants). governance.rs: 0% → 88.1% (52/59 viable mutations caught). state.rs: 34.8% → 100% (23/23 caught). 69 new value-asserting tests replace hollow `is_some()`/`is_empty()` existence checks.
- **ForgeSentinel** — CODEOWNERS, PR template, and SECURITY.md for open-source hardening.
- **CodeQL security scanning** — GitHub Actions workflow runs Rust static analysis on every push.
- **CI failure notifications** — failed builds automatically open a GitHub Issue via `failed-build-issue-action`.
- **GitHub Sponsors** — funding link added to repository.

### Fixed

- **Stargate PTY bugfixes** — backspace rendering in agent panes, attach/detach/expand state machine, PTY completion detection false-positives (pattern-disappeared guard added).
- **DX-033–036 TUI port** — subscription pacing, rate-limit detection, backoff, and provider rotation were headless-only; ported all four to the live TUI dashboard execution path.
- **Claude adapter `--verbose` flag** — `stream-json` mode requires `--verbose` for NDJSON output; missing flag caused buffered output instead of live streaming.
- **`forge init` next-steps ordering** — brain config step now appears before `plan --generate` in the post-init guidance (was reversed, confusing new users).

### Changed

- **362 tests** (340 unit + 10 CLI + 12 MCP), up from 200. Includes 69 new mutation-resistant governance and state tests.
- **Terminology**: "coordination" replaced with "orchestration" across all user-facing CLI output, README, and docs.
- **CI matrix**: Windows dropped from the test matrix — PTY allocation and `Instant`-based timing tests are not compatible with Windows CI runners. Linux + macOS remain.
- **MCP tool count**: corrected to 10 in all docs (was documented as 9 in several places).
- **README**: full public-launch rewrite with one-product framing, L2 spark mark logo, and accurate binary stats (v1.3.0, 362 tests, 10 MCP tools, 4 MB).

## [1.2.0] - 2026-02-13

### The UAT Commander

Forge 1.2 replaces the bare-bones `forge uat` REPL with a full ratatui TUI for human acceptance testing, adds live agent streaming to the dashboard, and fixes a UTF-8 crash.

### Added
- **DX-032: Standalone UAT TUI** — `forge uat` now launches a dedicated ratatui interface with task selector (filters out V-xxx verify subtasks), focused acceptance criteria view per task, finding capture with auto-classification, and pass/fail marking via keyboard shortcuts
- **DX-032: Inline UAT capture** — `forge uat "description"` one-shot mode captures a finding without opening the TUI
- **DX-029: Live agent streaming** — Claude adapter switched from `--output-format text` (buffered) to `stream-json` (real-time NDJSON). Dashboard agent panes now show live activity: `[Read] src/main.rs`, `[Bash] npm test`, `[Edit] src/foo.ts`
- **DX-030: Project name in dashboard header** — title now shows `FORGE DASHBOARD — voice-jib-jab — BUILD (12/17)` instead of generic header
- **DX-031: Freeze completion timer** — elapsed time stops counting when all tasks complete (was ticking forever)

### Fixed
- **UTF-8 truncation panic** — all 3 `truncate` functions (status.rs, plan.rs, app.rs) crashed on multi-byte characters like em dash. Fixed with `.chars().count()` + `.chars().take(n)` instead of byte slicing

### Changed
- 200 tests passing (178 unit + 10 CLI + 12 MCP), up from 179
- New files: `src/tui/uat_app.rs`, `src/tui/uat_ui.rs`

## [1.1.0] - 2026-02-11

### The Verifier

Forge 1.1 adds a complete verification lifecycle. After BUILD, the dashboard auto-transitions to VERIFY phase, generating verify subtasks for every build task. Failed verifications spawn fix+re-verify pairs (up to 3 retries). Human UAT captures findings interactively, and `forge plan --from-findings` converts them into fix tasks.

### Added
- **Phase lifecycle**: Build -> Verify -> Complete auto-transition in the TUI dashboard
- **`forge verify`**: Generate verify subtasks for completed build tasks (V-NNN IDs)
- **`forge uat`**: Interactive UAT REPL with keyword-based severity classification (Critical/High/Medium/Low/Positive)
- **`forge plan --from-findings`**: Convert UAT findings into fix tasks with phase=Fix, severity-based priority (P0-P3)
- **TaskPhase enum**: `Build`, `Verify`, `Fix` — lifecycle phase tracking per task
- **Task model extensions**: `parent_task`, `phase`, `retry_count` fields with backward-compatible serde
- **Finding model**: `FindingSeverity`, `FindingType`, `Finding` struct, `FindingManager` with JSON persistence
- **Verify/fix loop**: Failed verify tasks auto-generate fix + re-verify pairs (max 3 retries)
- **Dashboard phase indicator**: Title shows `FORGE DASHBOARD — BUILD (12/17)` with phase-specific progress
- **Hierarchical task display**: Subtasks indented under parents in dashboard and status views
- **Phase column in status**: `forge status` shows Phase (build/verify/fix) for each task

### Changed
- 179 tests passing (157 unit + 10 CLI + 12 MCP), up from 139
- Dashboard completion detection is now phase-aware (only completes after Verify→Complete transition)

## [1.0.0] - 2026-02-11

### The Autonomous Builder

Forge 1.0 is the first release where you can type `forge init && forge plan --generate && forge dashboard` and walk away. The dashboard orchestrates Claude, Codex, and Gemini in parallel, handles rate limits, commits per task, and stays open when done so you can review results.

### Added
- **DX-018: Rate Limit Backoff** — exponential backoff (10s→30s→60s→120s) with jitter when agents hit API rate limits. Per-agent tracking, max 5 retries, staggered restarts
- **DX-020: Key Legend** — footer bar shows keyboard shortcuts (`q:Quit | Tab:Focus | ↑↓:Nav | Enter:Detail | r:Retry | s:Shell | ?:Help`)
- **DX-021: Orphan Task Cleanup** — on startup, resets stale in-progress tasks to pending. On quit, resets all running tasks
- **DX-022: No Auto-Exit** — dashboard stays open on completion with summary banner. Press `q` to exit
- **DX-023: Interactive Terminal Panes** — scrollable agent output with `↑↓` when focused, `Tab` to cycle focus, visual border highlight
- **DX-025: Monotonic Task IDs** — `plan --generate` appends new tasks from highest existing ID. Never overwrites completed tasks. Adds `plan_version` field
- **DX-026: Priority Key Handling** — key events drain first via `try_recv()` loop before processing agent output. 100ms poll rate (was 250ms). Keys register instantly even under heavy agent output
- **DX-027: Shell Panes** — press `s` or `+` to spawn a `$SHELL` in the Summary pane. Type commands while agents work. `Ctrl+D` to close
- **DX-028: Git Auto-Commit** — after each task completes, runs `git add -A && git commit` with conventional format (`feat(T-007): Task title`). Configurable via `forge config git.auto_commit true|false`
- **DX-010: Full Task Table in Status** — `forge status` shows complete task board with ID, status (Ready/Blocked/Running/Done/Failed), agent, type, and color-coded dependencies
- **DX-011: Headless Autonomous Mode** — `forge run` (no args) runs all tasks in parallel headlessly. `--parallel N` limits concurrency, `--dry-run` shows execution plan without running. Same dependency-aware scheduling as dashboard
- **DX-019: Gemini Adapter Fix** — added `-p` flag for headless mode, `--yolo` + `--sandbox=false` in yolo permissions

### Changed
- 139 tests passing (117 unit + 10 CLI + 12 MCP), up from 71
- Source lines: ~10,650 (up from ~5,000)
- Binary size: 3.7 MB
- `--task` and `--agent` are now optional on `forge run`

## [0.3.0] - 2026-02-11

### Added
- **DX-014: TUI Dashboard** — `forge dashboard` launches a live terminal UI for multi-agent orchestration
  - Task board table with status icons, colors, and progress indicators (top 30%)
  - 2x2 agent pane grid with live streaming output from spawned processes (middle 50%)
  - Event log with timestamped entries (bottom 20%)
  - **Live execution**: spawns agent processes via `tokio::process::Command`, pipes stdout/stderr line-by-line to panes via `mpsc` channels
  - **Auto-scheduling**: dependency-aware task scheduling — when a task completes, unblocked tasks auto-start (up to `--parallel N`, default 3)
  - Keyboard navigation: `q`/`Esc` quit, `Tab` cycle focus, `↑↓` navigate tasks, `Enter` view detail, `r` retry failed
  - Panic hook restores terminal (disables raw mode + leaves alternate screen)
  - Ring buffer caps agent output at 200 lines per pane
  - Works over SSH (keyboard-only, no mouse required)
- **CLI flags**: `forge dashboard --watch` (read-only), `forge dashboard --parallel 4` (max concurrent agents)
- New dependencies: `ratatui = "0.29"`, `crossterm = "0.28"`
- 12 new TUI tests (unit tests for scheduling, rendering via TestBackend)
- `Eq` and `Hash` derives on `AgentType` for HashMap support

### Changed
- **71 tests** passing (49 unit + 10 integration + 12 MCP), up from 59

## [0.2.2] - 2026-02-11

### Added
- **DX-009: Spinner / progress indicators** — phased spinners during plan generation and task execution using `indicatif` crate
  - 5 phases in `plan --generate`: spec loading, codebase scan, task decomposition, agent assignment, disk write
  - Spinner during headless `run --task` execution with success/failure finish message
  - Removed `eprintln!` debug noise from OpenAI brain that clashed with spinner output
- **DX-017: Codebase-aware plan generation** — spec vs reality diff before task generation
  - New `scan_codebase()` in plan.rs: walks source dirs with `walkdir`, extracts file paths + line counts + export signatures
  - Token-budgeted to ~4000 tokens, 3 levels deep, skips node_modules/target/.git/dist/build
  - Combined spec + codebase inventory sent to brain with gap-only instructions
  - OpenAI brain system prompt updated to skip tasks for features that already exist
  - Rule-based brain creates "review" tasks instead of "implement" when matching files found
  - Greenfield projects (no source files) behave identically to before
- New dependencies: `indicatif = "0.17"`, `walkdir = "2"`

## [0.2.1] - 2026-02-11

### Added
- **DX-016: Smart Claude Adapter** — task-type-aware invocation replaces blanket `--dangerously-skip-permissions`
  - `task_type` field on Task struct (`design`, `implement`, `review`, `test`, `document`)
  - OpenAI brain classifies task types during `plan --generate`
  - Rule-based brain uses keyword heuristics for task type classification
  - Claude adapter scopes `--allowedTools` per task type (e.g., review tasks are read-only)
  - Task-type-aware `--max-turns` (design: 30, review/test: 20, others: default)
  - Type column in plan table and `plan.md` output

### Changed
- `design` tasks get full permissions + architecture-focused prompts
- `review`/`test` tasks restricted to `Read,Glob,Grep,Bash` (no file mutations)
- `document` tasks get `Write,Edit,Read,Glob,Grep` (no Bash)
- `implement` tasks get `Write,Edit,Read,Glob,Grep,Bash` (focused toolset)
- Unknown/legacy tasks fall back to `--dangerously-skip-permissions` for backward compat

## [0.2.0] - 2026-02-11

### Added
- **Per-agent auth config**: `forge config claude.auth subscription|api` — controls whether API keys are passed to CLI subprocesses or stripped (defaults to `subscription` for Pro/Max users)
- **YOLO permissions mode**: `forge config claude.permissions yolo` — full autonomy with `--dangerously-skip-permissions` for Claude, `--full-auto` for Codex, `--sandbox=false` for Gemini
- **Async adapter execution**: Adapters now use `tokio::process::Command` via `execute_command_async()` for non-blocking agent execution
- **`build_command()` trait method**: Adapters expose a `build_command()` that returns `std::process::Command`, decoupling command construction from execution
- **CEO Mode autonomous loop**: `forge start --ceo` retries failed tasks across multiple passes with 30s cooldown between passes
- **Parallel multi-agent execution**: `run_parallel()` spawns one tokio task per agent type, each managing its own task queue
- **Transient error detection**: Retries on "credit balance too low", rate limits, timeouts, and 500 errors
- DX backlog document (`DX-BACKLOG.md`) from live dogfood sessions

### Fixed
- **DX-001**: Init now globs all `*.md` + `docs/*.md` files (was hardcoded to 4 files)
- **DX-002**: Init scaffolds `governance.json` during project setup
- **DX-003**: `plan --generate` reads project context and calls AI brain (was static template)
- **DX-004/005**: Plan generates real tasks to `.forge/tasks/` (no more phantom T-001)
- **DX-006**: Config output shows usage hints
- **DX-007**: Better error messages for positional config syntax
- **DX-008**: Brain selection now affects plan generation output
- **DX-012**: `ANTHROPIC_API_KEY` no longer leaks to Claude CLI subprocess (uses `.env_remove()`)
- Resolve all P1-P3 UAT friction points (5 fixes)

### Changed
- `ToolAdapter` trait: `execute_headless()` now has default implementation using `build_command()` + `process_output()`
- Adapter trait requires `auth_mode` and `permissions` parameters
- 59 tests passing (37 unit + 10 CLI + 12 MCP)

## [0.1.2] - 2026-02-09

### Added
- `forge start` command for fully autonomous multi-agent orchestration
- `forge start --loop` / `--ceo` for CEO Mode (zero-human-in-the-loop)
- Retry logic with progress bar and summary report in `forge start`
- Smart dependency timeout — waits while other agents make progress
- Human walkthrough guide (`docs/human-walkthrough.md`)

### Fixed
- Add `--skip-git-repo-check` to Codex adapter
- Add `500` and `api_error` to transient error retry patterns for OpenAI

## [0.1.1] - 2026-02-08

### Fixed
- Critical DX fixes: OpenAI brain API integration, all adapter spawn commands, tool auto-detection
- Codex, Claude, and Gemini adapters now produce correct shell commands
- OpenAI brain properly reads API key from `.env` and `~/.forge/.env`
- Tool detection works across Linux, macOS, and Windows

## [0.1.0] - 2026-02-08

### Added
- **Core engine**: TaskManager, StateManager, EventLogger, PlanManager, KnowledgeManager, GovernanceChecker
- **CLI commands**: `forge init`, `forge plan --generate`, `forge status`, `forge run`, `forge sync`, `forge config`
- **MCP server**: 9 JSON-RPC 2.0 tools for real-time AI-tool integration (`forge mcp`)
- **Pluggable brain**: RuleBasedBrain (free heuristic) and OpenAIBrain (gpt-4.1)
- **Adapters**: Claude Code, Codex CLI, Gemini CLI — headless task execution
- **Knowledge flywheel**: Capture, auto-classify, search, and SKILL.md generation
- **Governance**: 5-dimension health checks (documentation, architecture, task health, knowledge, drift)
- **File locking**: Automatic conflict prevention when agents claim tasks
- **Drift detection**: Vision alignment scoring via ForgeBrain against SPEC.md
- CI/CD pipeline with GitHub Actions, install script, and Windows support
- Animated SVG banner for README
- 51 tests (30 unit + 9 CLI + 12 MCP integration)

[Unreleased]: https://github.com/nxtg-ai/forge-orchestrator/compare/v1.11.0...HEAD
[1.11.0]: https://github.com/nxtg-ai/forge-orchestrator/compare/v1.10.0...v1.11.0
[1.10.0]: https://github.com/nxtg-ai/forge-orchestrator/compare/v1.9.1...v1.10.0
[1.9.1]: https://github.com/nxtg-ai/forge-orchestrator/compare/v1.9.0...v1.9.1
[1.9.0]: https://github.com/nxtg-ai/forge-orchestrator/compare/v1.8.9...v1.9.0
[1.8.9]: https://github.com/nxtg-ai/forge-orchestrator/compare/v1.8.8...v1.8.9
[1.8.8]: https://github.com/nxtg-ai/forge-orchestrator/compare/v1.8.7...v1.8.8
[1.8.7]: https://github.com/nxtg-ai/forge-orchestrator/compare/v1.8.6...v1.8.7
[1.8.6]: https://github.com/nxtg-ai/forge-orchestrator/compare/v1.8.5...v1.8.6
[1.8.5]: https://github.com/nxtg-ai/forge-orchestrator/compare/v1.8.4...v1.8.5
[1.8.4]: https://github.com/nxtg-ai/forge-orchestrator/compare/v1.8.3...v1.8.4
[1.8.3]: https://github.com/nxtg-ai/forge-orchestrator/compare/v1.8.2...v1.8.3
[1.8.2]: https://github.com/nxtg-ai/forge-orchestrator/compare/v1.8.1...v1.8.2
[1.8.1]: https://github.com/nxtg-ai/forge-orchestrator/compare/v1.8.0...v1.8.1
[1.8.0]: https://github.com/nxtg-ai/forge-orchestrator/compare/v1.7.1...v1.8.0
[1.7.1]: https://github.com/nxtg-ai/forge-orchestrator/compare/v1.7.0...v1.7.1
[1.3.0]: https://github.com/nxtg-ai/forge-orchestrator/compare/v1.2.0...v1.3.0
[1.2.0]: https://github.com/nxtg-ai/forge-orchestrator/compare/v1.1.0...v1.2.0
[1.1.0]: https://github.com/nxtg-ai/forge-orchestrator/compare/v1.0.0...v1.1.0
[1.0.0]: https://github.com/nxtg-ai/forge-orchestrator/compare/v0.3.0...v1.0.0
[0.3.0]: https://github.com/nxtg-ai/forge-orchestrator/compare/v0.2.2...v0.3.0
[0.2.2]: https://github.com/nxtg-ai/forge-orchestrator/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/nxtg-ai/forge-orchestrator/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/nxtg-ai/forge-orchestrator/compare/v0.1.2...v0.2.0
[0.1.2]: https://github.com/nxtg-ai/forge-orchestrator/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/nxtg-ai/forge-orchestrator/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/nxtg-ai/forge-orchestrator/releases/tag/v0.1.0
