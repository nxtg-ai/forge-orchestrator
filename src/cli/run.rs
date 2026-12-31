use crate::adapters::claude::ClaudeAdapter;
use crate::adapters::codex::CodexAdapter;
use crate::adapters::context_file::without_forge;
use crate::adapters::ending::{self, Ending, Heard, Together};
use crate::adapters::gemini::{GeminiAdapter, key_not_used};
use crate::adapters::{ExecutionResult, ToolAdapter};
use crate::consent::agent_settings;
use crate::core::event::{EventLogger, EventType, ForgeEvent};
use crate::core::file_name::file_in;
use crate::core::reserve::{self, Reserved, Running};
use crate::core::state::StateManager;
use crate::core::task::{AgentType, CompletedBySource, Task, TaskManager, TaskStatus};
use crate::core::whole_file::GIT_ADD_ALL;
use crate::tui::app::commit_type_for_task;
use colored::Colorize;
use indicatif::{ProgressBar, ProgressStyle};
use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

fn spinner_style() -> ProgressStyle {
    ProgressStyle::default_spinner()
        .template("  {spinner:.cyan} {msg}")
        .unwrap()
        .tick_strings(&[
            "\u{280b}", "\u{2819}", "\u{2839}", "\u{2838}", "\u{283c}", "\u{2834}", "\u{2826}",
            "\u{2827}", "\u{2807}", "\u{280f}", " ",
        ])
}

/// Runs one task. Returns the exit code, see [`exit_code`].
pub async fn execute(project_root: &Path, task_id: &str, agent_name: &str) -> anyhow::Result<i32> {
    let forge_dir = project_root.join(".forge");

    if !forge_dir.exists() {
        println!(
            "{} Forge is not initialized. Run {} first.",
            "!".yellow(),
            "forge init".cyan()
        );
        return Ok(EXIT_NOT_DONE);
    }

    let task_mgr = TaskManager::new(&forge_dir);
    let state_mgr = StateManager::new(&forge_dir);
    let event_logger = EventLogger::new(&forge_dir);

    if let Err(e) = task_mgr.get_task(task_id) {
        println!("{} Task {} not opened: {e}", "✗".red(), task_id.cyan());
        return Ok(EXIT_NOT_DONE);
    }

    // Parse agent type
    let agent_type: AgentType = agent_name.parse()?;
    // Per-agent settings, as far as the user has allowed them. Fails before the task is touched.
    let (auth_mode, permissions) = agent_settings(project_root, &agent_type.to_string())?;

    // Check for file conflicts, reserve the files and mark the task, in one step
    let running = Running::start(&forge_dir)?;
    let task = match state_mgr.reserve(task_id, &agent_type, Some(&running), true)? {
        Reserved::Yes(task) => *task,
        Reserved::Held(held) => {
            println!(
                "{} File conflict detected! The following files are locked:",
                "✗".red()
            );
            for lock in &held {
                println!(
                    "  {} locked by task {} ({})",
                    reserve::shown(&lock.files.join(", ")).yellow(),
                    reserve::shown(&lock.task_id).cyan(),
                    lock.agent.to_string().dimmed()
                );
            }
            return Ok(EXIT_LEFT_TO_OTHERS);
        }
        Reserved::NotPending(status) => {
            println!(
                "{} Task {} is being worked on already ({status:?})",
                "✗".red(),
                task_id.cyan()
            );
            return Ok(EXIT_LEFT_TO_OTHERS);
        }
    };

    // Log start event
    event_logger.log(
        &ForgeEvent::new(EventType::TaskStarted, format!("Task {task_id} started"))
            .with_task(task_id)
            .with_agent(agent_type.clone()),
    )?;

    for line in ending::read_only_ahead(project_root, [(&task, agent_type.clone())]) {
        println!("  {} {line}", "!".yellow());
    }

    // Build command via adapter, execute asynchronously with spinner
    let sp = ProgressBar::new_spinner();
    sp.set_style(spinner_style());
    sp.set_message(format!("Running {} on {}...", agent_name, task_id));
    sp.enable_steady_tick(std::time::Duration::from_millis(80));

    let mut cmd = build_adapter_command(&task, project_root, &agent_type, &auth_mode, &permissions);
    running.hand_to(&mut cmd);
    let together = Together::default();
    together.begin(project_root, &task, &agent_type, &permissions);
    let (result, heard) = match ending::run(cmd, &agent_type).await {
        Ok(ended) => ended,
        Err(e) => {
            state_mgr.end(task_id, Some(&running), |t| t.status = TaskStatus::Failed)?;
            return Err(e);
        }
    };

    // Save result
    let results_dir = forge_dir.join("results");
    std::fs::create_dir_all(&results_dir)?;
    std::fs::write(file_in(&results_dir, task_id, "txt")?, &result.output)?;

    let ending = result
        .success
        .then(|| together.judge(project_root, &task, &heard, Some(&running)));
    let done = ending.as_ref().is_some_and(Ending::is_done);

    // Update task status based on result, and unlock its files
    let by = agent_type.clone();
    state_mgr.end(task_id, Some(&running), |task| {
        if done {
            task.status = TaskStatus::Completed;
            task.completed_at = Some(chrono::Utc::now());
            task.completed_by = Some(by);
            task.completed_by_source = Some(CompletedBySource::Engine);
        } else {
            not_done(task);
        }
    })?;
    if done {
        sp.finish_and_clear();
        let but = but_empty(ending.as_ref());
        println!("  {} {} completed{but}", "✓".green(), task_id);
        if let Some(note) = ending.as_ref().and_then(Ending::note) {
            println!("  {} {note}", "!".yellow());
        }

        event_logger.log(
            &ForgeEvent::new(
                EventType::TaskCompleted,
                format!(
                    "Task {task_id} completed{but} (exit code: {})",
                    result.exit_code
                ),
            )
            .with_task(task_id)
            .with_agent(agent_type),
        )?;
    } else if let Some(Ending::NotDone { why, .. }) = &ending {
        sp.finish_and_clear();
        println!("  {} {} not completed: {why}", "✗".red(), task_id);
        println!("  Then: forge run --task {task_id} --agent {agent_type}");

        event_logger.log(
            &ForgeEvent::new(
                EventType::TaskFailed,
                format!("Task {task_id} not completed: {why}"),
            )
            .with_task(task_id)
            .with_agent(agent_type),
        )?;
    } else {
        sp.finish_and_clear();
        println!(
            "  {} {} failed (exit code: {})",
            "✗".red(),
            task_id,
            result.exit_code
        );
        if let Some(key) = key_not_used(project_root, &agent_type) {
            println!("  {} {key}", "!".yellow());
        }

        event_logger.log(
            &ForgeEvent::new(
                EventType::TaskFailed,
                format!("Task {task_id} failed (exit code: {})", result.exit_code),
            )
            .with_task(task_id)
            .with_agent(agent_type),
        )?;
    }

    // Show output preview
    println!();
    println!("{}", "Output (first 500 chars):".dimmed());
    let preview: String = result.output.chars().take(500).collect();
    println!("{preview}");
    println!();
    println!(
        "Full output saved to: {}",
        format!(".forge/results/{task_id}.txt").cyan()
    );

    Ok(if done { 0 } else { EXIT_NOT_DONE })
}

/// A task that an agent ended without doing it. The agent can have reported it as done through MCP.
pub(crate) fn not_done(task: &mut Task) {
    task.status = TaskStatus::Failed;
    task.completed_at = None;
    task.completed_by = None;
    task.completed_by_source = None;
}

/// Build the adapter command for a given agent type.
fn build_adapter_command(
    task: &Task,
    project_root: &Path,
    agent: &AgentType,
    auth_mode: &str,
    permissions: &str,
) -> std::process::Command {
    match agent {
        AgentType::Claude | AgentType::Any => {
            ClaudeAdapter.build_command(task, project_root, auth_mode, permissions)
        }
        AgentType::Codex => CodexAdapter.build_command(task, project_root, auth_mode, permissions),
        AgentType::Gemini => {
            GeminiAdapter.build_command(task, project_root, auth_mode, permissions)
        }
    }
}

/// What to add behind "completed".
pub(crate) fn but_empty(ending: Option<&Ending>) -> &'static str {
    match ending {
        Some(Ending::Empty) => ", but no file changed",
        _ => "",
    }
}

/// The end of an agent: its task, and what it said, unless it could not start.
type Ended = (String, AgentType, Option<(ExecutionResult, Heard)>);

/// What one auto-commit attempt did.
#[derive(Debug, PartialEq)]
enum AutoCommit {
    Committed,
    /// The tree had nothing to commit; not an error.
    NothingToCommit,
    /// git failed; holds git's stderr (or the spawn error).
    Failed(String),
}

/// `git` in `project_root`. The inherited `GIT_DIR`, `GIT_WORK_TREE` and `GIT_INDEX_FILE` are
/// cleared, so the commit always lands in the project's own repo, even when forge runs inside a
/// git hook or another tool that sets them.
fn project_git(project_root: &Path) -> std::process::Command {
    let mut cmd = std::process::Command::new("git");
    cmd.current_dir(project_root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    cmd
}

fn stderr_of(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_string()
}

/// Whether all that git has to commit is what forge itself wrote: its folder, and its part of `CLAUDE.md`
/// and the like. A commit in the name of a task would say that the task did something.
pub(crate) fn only_forges_own(project_root: &Path) -> bool {
    let git = |args: &[&str]| {
        let output = project_git(project_root).args(args).output().ok()?;
        output.status.success().then_some(output.stdout)
    };
    let Some(changed) = git(&[
        "status",
        "--porcelain",
        "-z",
        "--no-renames",
        "--untracked-files=all",
    ]) else {
        return false;
    };
    let own = |entry: &[u8]| {
        let entry = String::from_utf8_lossy(entry);
        let Some(name) = entry.get(3..) else {
            return false;
        };
        if name.starts_with(".forge/") {
            return true;
        }
        if !["CLAUDE.md", "AGENTS.md", "ANTIGRAVITY.md"].contains(&name) {
            return false;
        }
        let rest = |text: &str| without_forge(name, text).trim().to_string();
        let before = git(&["show", &format!("HEAD:{name}")]).unwrap_or_default();
        std::fs::read_to_string(project_root.join(name))
            .is_ok_and(|now| rest(&now) == rest(&String::from_utf8_lossy(&before)))
    };
    let mut entries = changed.split(|byte| *byte == 0).filter(|e| !e.is_empty());
    !changed.is_empty() && entries.all(own)
}

/// Stage everything in `project_root` and commit it with `message`.
fn auto_commit(project_root: &Path, message: &str) -> AutoCommit {
    match project_git(project_root).args(GIT_ADD_ALL).output() {
        Ok(o) if o.status.success() => {}
        Ok(o) => return AutoCommit::Failed(format!("git add: {}", stderr_of(&o))),
        Err(e) => return AutoCommit::Failed(format!("git add: {e}")),
    }
    // `diff --cached --quiet` exits 0 when nothing is staged, 1 when something is. Checking it
    // first tells "nothing to commit" apart from a real failure without parsing git's messages.
    match project_git(project_root)
        .args(["diff", "--cached", "--quiet"])
        .status()
    {
        Ok(st) if st.success() => return AutoCommit::NothingToCommit,
        Ok(st) if st.code() == Some(1) => {}
        Ok(st) => return AutoCommit::Failed(format!("git diff --cached exited {st}")),
        Err(e) => return AutoCommit::Failed(format!("git diff --cached: {e}")),
    }
    match project_git(project_root)
        .args(["commit", "-m", message])
        .output()
    {
        Ok(o) if o.status.success() => AutoCommit::Committed,
        Ok(o) => AutoCommit::Failed(format!("git commit: {}", stderr_of(&o))),
        Err(e) => AutoCommit::Failed(format!("git commit: {e}")),
    }
}

/// Run git auto-commit for a completed task (headless mode).
fn git_auto_commit_headless(forge_dir: &Path, project_root: &Path, task: &Task, agent: &AgentType) {
    let state_mgr = StateManager::new(forge_dir);
    let enabled = state_mgr.load().map(|s| s.git.auto_commit).unwrap_or(true);

    if !enabled || !project_root.join(".git").exists() || only_forges_own(project_root) {
        return;
    }

    let commit_type = commit_type_for_task(task.task_type.as_deref());
    let message = format!("{}({}): {}", commit_type, task.id, task.title);

    println!(
        "  {} auto-commit: {}({}) by {}",
        "⟳".dimmed(),
        commit_type,
        task.id,
        agent
    );

    match auto_commit(project_root, &message) {
        AutoCommit::Committed => {
            println!("  {} committed: {}", "⟳".green(), message.dimmed());
        }
        AutoCommit::NothingToCommit => {}
        AutoCommit::Failed(err) => {
            eprintln!(
                "  {} auto-commit failed for {}: {}",
                "✗".red(),
                task.id,
                err
            );
        }
    }
}

/// Autonomous headless execution: run all tasks in parallel with dependency awareness.
pub async fn execute_all(
    project_root: &Path,
    parallel_limit: usize,
    dry_run: bool,
) -> anyhow::Result<i32> {
    let forge_dir = project_root.join(".forge");

    if !forge_dir.exists() {
        println!(
            "{} Forge is not initialized. Run {} first.",
            "!".yellow(),
            "forge init".cyan()
        );
        return Ok(EXIT_NOT_DONE);
    }

    let task_mgr = TaskManager::new(&forge_dir);
    let state_mgr = StateManager::new(&forge_dir);

    if task_mgr.list_tasks()?.is_empty() {
        println!(
            "{} No tasks found. Run {} first.",
            "!".yellow(),
            "forge plan --generate".cyan()
        );
        return Ok(0);
    }

    let running_forge = Running::start(&forge_dir)?;
    // Tasks that a forge left behind when it ended (same as dashboard DX-021)
    state_mgr.free_left_behind()?;
    let tasks = task_mgr.list_tasks()?;

    let total = tasks.len();
    let completed_count = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Completed)
        .count();

    println!();
    println!("{}", "FORGE — Autonomous Execution".bold());
    println!("{}", "=".repeat(40));
    println!(
        "  Tasks: {} total, {} already done, {} to run",
        total,
        completed_count,
        total - completed_count
    );
    println!("  Parallel: {}", parallel_limit);
    if parallel_limit > 1
        && let Some(silent) = reserve::without_files(&tasks)
    {
        println!("  {} {silent}", "!".yellow());
    }
    println!();

    if dry_run {
        println!("{}", "Dry run — showing execution plan:".yellow());
        let completed_ids: Vec<String> = tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Completed)
            .map(|t| t.id.clone())
            .collect();

        for task in &tasks {
            if task.status == TaskStatus::Completed {
                println!("  {} {} (already done)", "✓".green(), task.id);
                continue;
            }
            let agent = task
                .assigned_to
                .as_ref()
                .map(|a| a.to_string())
                .unwrap_or_else(|| "auto".into());
            if task.is_blocked(&completed_ids) {
                let pending_deps: Vec<_> = task
                    .depends_on
                    .iter()
                    .filter(|d| !completed_ids.contains(d))
                    .map(|d| d.as_str())
                    .collect();
                println!(
                    "  {} {} [{}] — blocked by {}",
                    "⏳".yellow(),
                    task.id,
                    agent,
                    pending_deps.join(", ")
                );
            } else {
                println!("  {} {} [{}] — ready", "○".white(), task.id, agent);
            }
        }
        println!();
        println!("Run without {} to execute.", "--dry-run".cyan());
        return Ok(0);
    }

    let ahead = tasks
        .iter()
        .filter(|task| task.status == TaskStatus::Pending)
        .map(|task| (task, agent_for(task)));
    for line in ending::read_only_ahead(project_root, ahead) {
        println!("  {} {line}", "!".yellow());
    }

    // Main loop: keep going until all done or stuck
    let start_time = Instant::now();
    let together = Together::default();
    let mut running: HashMap<String, tokio::task::JoinHandle<Ended>> = HashMap::new();
    // What each waiting task was last said to wait for, and since when only claims are in the way.
    let mut said: HashMap<String, String> = HashMap::new();
    let mut only_claims_since: Option<Instant> = None;
    let mut left_to_others = false;

    loop {
        let tasks = task_mgr.list_tasks()?;
        let completed_ids: Vec<String> = tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Completed)
            .map(|t| t.id.clone())
            .collect();

        // Check if all done
        let all_done = tasks
            .iter()
            .all(|t| matches!(t.status, TaskStatus::Completed | TaskStatus::Failed));
        if all_done && running.is_empty() {
            break;
        }

        // Find unblocked pending tasks
        let ready: Vec<&Task> = tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Pending && !t.is_blocked(&completed_ids))
            .collect();

        // Spawn up to parallel_limit. A task whose files are held waits; the next one may start.
        let mut started = false;
        for task in ready {
            if running.len() >= parallel_limit.max(1) {
                break;
            }
            let agent = agent_for(task);
            if together.would_be_refused(project_root, task, &agent) {
                continue;
            }

            let (auth_mode, permissions) = agent_settings(project_root, &agent.to_string())?;

            match state_mgr.reserve(&task.id, &agent, Some(&running_forge), false)? {
                Reserved::Yes(_) => {}
                Reserved::Held(held) => {
                    let waits = reserve::waits_for(&held);
                    if said.get(&task.id) != Some(&waits) {
                        let id = reserve::shown(&task.id);
                        println!("  {} {id} waits for {waits}", "⏳".yellow());
                        said.insert(task.id.clone(), waits);
                    }
                    continue;
                }
                // Another forge or an agent took it a moment ago.
                Reserved::NotPending(_) => continue,
            }
            started = true;

            println!("  {} {} started on {}", "▶".cyan(), task.id, agent);

            let task_clone = task.clone();
            let agent_clone = agent.clone();
            let mut cmd =
                build_adapter_command(task, project_root, &agent, &auth_mode, &permissions);
            running_forge.hand_to(&mut cmd);
            together.begin(project_root, task, &agent, &permissions);

            let handle = tokio::spawn(async move {
                let ended = ending::run(cmd, &agent_clone).await.ok();
                (task_clone.id, agent_clone, ended)
            });

            running.insert(task.id.clone(), handle);
        }

        // Check for completed handles
        let mut finished = Vec::new();
        for (task_id, handle) in &running {
            if handle.is_finished() {
                finished.push(task_id.clone());
            }
        }

        let finished_one = !finished.is_empty();
        for task_id in finished {
            if let Some(handle) = running.remove(&task_id) {
                match handle.await {
                    Ok((tid, agent, ended)) => {
                        let exit_code = ended.as_ref().map_or(-1, |(r, _)| r.exit_code);
                        if let Ok(task) = task_mgr.get_task(&tid) {
                            let ending = match &ended {
                                Some((result, heard)) if result.success => Some(together.judge(
                                    project_root,
                                    &task,
                                    heard,
                                    Some(&running_forge),
                                )),
                                _ => {
                                    together.forget(&tid);
                                    None
                                }
                            };
                            if let Some((result, _)) = &ended {
                                std::fs::create_dir_all(forge_dir.join("results"))?;
                                let file = file_in(&forge_dir.join("results"), &tid, "txt")?;
                                std::fs::write(file, &result.output)?;
                            }
                            let mut updated = task;
                            if ending.as_ref().is_some_and(Ending::is_done) {
                                updated.status = TaskStatus::Completed;
                                updated.completed_at = Some(chrono::Utc::now());
                                println!(
                                    "  {} {} completed{} (exit {})",
                                    "✓".green(),
                                    tid,
                                    but_empty(ending.as_ref()),
                                    exit_code
                                );
                                if let Some(note) = ending.as_ref().and_then(Ending::note) {
                                    println!("    {} {note}", "!".yellow());
                                }
                                if ending.as_ref().is_some_and(Ending::left_work) {
                                    git_auto_commit_headless(
                                        &forge_dir,
                                        project_root,
                                        &updated,
                                        &agent,
                                    );
                                }
                            } else {
                                not_done(&mut updated);
                                match ending {
                                    Some(Ending::NotDone { why, read_only }) => {
                                        println!("  {} {} not completed: {why}", "✗".red(), tid);
                                        say_no_more(&agent, read_only);
                                    }
                                    _ => {
                                        println!(
                                            "  {} {} failed (exit {})",
                                            "✗".red(),
                                            tid,
                                            exit_code
                                        );
                                        if let Some(key) = key_not_used(project_root, &agent) {
                                            println!("    {} {key}", "!".yellow());
                                        }
                                    }
                                }
                            }
                            let end = |t: &mut Task| {
                                if updated.status == TaskStatus::Failed {
                                    return not_done(t);
                                }
                                t.status = updated.status;
                                t.completed_at = updated.completed_at.or(t.completed_at);
                            };
                            state_mgr.end(&tid, Some(&running_forge), end)?;
                        }
                    }
                    Err(e) => {
                        println!("  {} {} panicked: {}", "✗".red(), task_id, e);
                        let fail = |t: &mut Task| t.status = TaskStatus::Failed;
                        state_mgr.end(&task_id, Some(&running_forge), fail)?;
                    }
                }
            }
        }

        // Nothing of ours works, and nothing could start: is anybody else in the way?
        if running.is_empty() && !started && !finished_one {
            // One look, which also takes over what a forge that ended has left. Everything below goes by
            // it: a task that ends in the meantime is for the next look.
            let look = state_mgr.look()?;
            let refused =
                |task: &Task| together.would_be_refused(project_root, task, &agent_for(task));
            if look.can_start(|task| !refused(task)) {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                continue;
            }
            let (not_started, pending): (Vec<_>, Vec<_>) = look
                .tasks
                .iter()
                .filter(|t| t.status == TaskStatus::Pending)
                .partition(|t| refused(t));
            let with_others: Vec<_> = look
                .tasks
                .iter()
                .filter(|t| matches!(t.status, TaskStatus::InProgress | TaskStatus::Assigned))
                .collect();

            // A forge that runs will finish or end. A claim through MCP can stay for ever.
            let by_a_forge =
                |id: &str| look.locks.get(id).is_some_and(|lock| lock.holder.is_some());
            let way = look.in_the_way(|_| true);
            if way.forge {
                only_claims_since = None;
            } else if with_others.is_empty() {
                if !not_started.is_empty() {
                    let ids: Vec<_> = not_started.iter().map(|t| reserve::shown(&t.id)).collect();
                    println!();
                    println!(
                        "  {} not started, because their tool is read-only: {}",
                        "!".yellow(),
                        ids.join(", ")
                    );
                }
                if !pending.is_empty() {
                    println!();
                    println!(
                        "  {} {} tasks blocked — dependencies failed or circular",
                        "!".yellow(),
                        pending.len()
                    );
                    for t in &pending {
                        println!(
                            "    {} blocked by: {}",
                            t.id.dimmed(),
                            t.depends_on.join(", ")
                        );
                    }
                }
                break;
            } else if way.claims.is_empty()
                || only_claims_since.get_or_insert_with(Instant::now).elapsed() >= claim_wait()
            {
                left_to_others = true;
                println!();
                for t in &with_others {
                    println!(
                        "  {} {} is not finished, and not with this run ({})",
                        "!".yellow(),
                        t.id,
                        if by_a_forge(&t.id) {
                            "another forge works on it".to_string()
                        } else {
                            format!(
                                "claimed through MCP; give it back with: forge sync --give-back {}",
                                t.id
                            )
                        }
                    );
                }
                for t in &pending {
                    println!("  {} {} did not start", "!".yellow(), t.id);
                }
                break;
            }
        } else {
            only_claims_since = None;
        }

        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
    }

    // Summary
    let elapsed = start_time.elapsed();
    let tasks = task_mgr.list_tasks()?;
    let completed = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Completed)
        .count();
    let failed = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Failed)
        .count();

    println!();
    println!("{}", "─".repeat(40));
    println!(
        "  {} {}/{} completed, {} failed in {:.0}s",
        if failed == 0 {
            "✓".green()
        } else {
            "!".yellow()
        },
        completed,
        total,
        failed,
        elapsed.as_secs_f64()
    );
    say_try_again(&tasks);
    println!();

    Ok(exit_code(&tasks, left_to_others))
}

/// The way on for each task that failed, also in an earlier run: no run takes it up by itself.
pub(crate) fn say_try_again<'a>(tasks: impl IntoIterator<Item = &'a Task>) {
    let failed: Vec<&Task> = tasks
        .into_iter()
        .filter(|t| t.status == TaskStatus::Failed)
        .collect();
    if failed.is_empty() {
        return;
    }
    println!();
    println!("  Not done. When the cause is out of the way:");
    for task in failed.iter().take(10) {
        let (id, agent) = (reserve::shown(&task.id), agent_for(task));
        println!(
            "    {}",
            format!("forge run --task {id} --agent {agent}").cyan()
        );
    }
    if failed.len() > 10 {
        println!("    and {} more, see: forge status", failed.len() - 10);
    }
}

/// The agent a task goes to.
pub(crate) fn agent_for(task: &Task) -> AgentType {
    match &task.assigned_to {
        None | Some(AgentType::Any) => AgentType::Claude,
        Some(agent) => agent.clone(),
    }
}

/// After a refusal of the tool as a whole.
pub(crate) fn say_no_more(agent: &AgentType, read_only: bool) {
    if read_only {
        println!(
            "    {} {agent} gets no further task that has to write, until this is changed",
            "!".yellow()
        );
    }
}

/// A task failed, or could not start because of one that failed.
pub(crate) const EXIT_NOT_DONE: i32 = 1;

/// `forge run` ended while a task was with somebody else: a claim through MCP, or another forge.
pub(crate) const EXIT_LEFT_TO_OTHERS: i32 = 3;

/// What a run says with its exit code: 0 only when everything it was asked for is done.
pub(crate) fn exit_code<'a>(
    tasks: impl IntoIterator<Item = &'a Task>,
    left_to_others: bool,
) -> i32 {
    let open: Vec<&TaskStatus> = tasks
        .into_iter()
        .map(|t| &t.status)
        .filter(|status| **status != TaskStatus::Completed)
        .collect();
    if open.contains(&&TaskStatus::Failed) {
        EXIT_NOT_DONE
    } else if left_to_others {
        EXIT_LEFT_TO_OTHERS
    } else if !open.is_empty() {
        EXIT_NOT_DONE
    } else {
        0
    }
}

/// How long a run that has nothing else to do waits for a claim through MCP: ten minutes, or
/// `FORGE_CLAIM_WAIT_SECS`.
pub(crate) fn claim_wait() -> std::time::Duration {
    let secs = std::env::var("FORGE_CLAIM_WAIT_SECS")
        .ok()
        .and_then(|secs| secs.parse().ok())
        .unwrap_or(600);
    std::time::Duration::from_secs(secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_adapter_command_claude() {
        let task = make_test_task("T-001");
        let cmd = build_adapter_command(
            &task,
            Path::new("/tmp"),
            &AgentType::Claude,
            "subscription",
            "safe",
        );
        let prog = cmd.get_program().to_str().unwrap_or("");
        assert!(
            prog.contains("claude"),
            "expected claude in program: {prog}"
        );
    }

    #[test]
    fn test_build_adapter_command_any_defaults_to_claude() {
        let task = make_test_task("T-001");
        let cmd_any = build_adapter_command(
            &task,
            Path::new("/tmp"),
            &AgentType::Any,
            "subscription",
            "safe",
        );
        let cmd_claude = build_adapter_command(
            &task,
            Path::new("/tmp"),
            &AgentType::Claude,
            "subscription",
            "safe",
        );
        assert_eq!(
            cmd_any.get_program().to_str(),
            cmd_claude.get_program().to_str()
        );
    }

    #[test]
    fn test_build_adapter_command_codex() {
        let task = make_test_task("T-001");
        let cmd = build_adapter_command(&task, Path::new("/tmp"), &AgentType::Codex, "api", "yolo");
        let prog = cmd.get_program().to_str().unwrap_or("");
        assert!(prog.contains("codex"), "expected codex in program: {prog}");
    }

    #[test]
    fn test_build_adapter_command_antigravity() {
        let task = make_test_task("T-001");
        let cmd = build_adapter_command(
            &task,
            Path::new("/tmp"),
            &AgentType::Gemini,
            "subscription",
            "safe",
        );
        let prog = cmd.get_program().to_str().unwrap_or("");
        assert!(
            prog.contains("agy"),
            "expected agy (Antigravity CLI) in program, got: {prog}"
        );
    }

    fn make_test_task(id: &str) -> Task {
        Task {
            id: id.to_string(),
            title: format!("Test task {id}"),
            description: "test".to_string(),
            spec_text: None,
            status: TaskStatus::Pending,
            assigned_to: None,
            task_type: Some("implement".to_string()),
            depends_on: vec![],
            locked_files: vec![],
            acceptance_criteria: vec![],
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            completed_at: None,
            plan_version: None,
            parent_task: None,
            phase: None,
            retry_count: 0,
            verified_by: None,
            verified_at: None,
            result_summary: None,
            completed_by: None,
            completed_by_source: None,
        }
    }

    /// `git` in a scratch repo for test setup and checks. The inherited git environment
    /// (`GIT_DIR` from a hook, and the like) is cleared so it can never reach the caller's repo.
    fn scratch_git(dir: &Path, args: &[&str]) -> std::process::Output {
        std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .expect("run git")
    }

    /// A fresh repo with a local identity and no signing or global hooks, so commits work on CI.
    fn scratch_repo(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("forge-auto-commit-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.name", "Forge Test"],
            vec!["config", "user.email", "forge-test@example.com"],
            vec!["config", "commit.gpgsign", "false"],
            vec!["config", "core.hooksPath", ".git/hooks"],
        ] {
            assert!(scratch_git(&dir, &args).status.success(), "git {args:?}");
        }
        dir
    }

    fn commit_count(dir: &Path) -> usize {
        let out = scratch_git(dir, &["rev-list", "--count", "--all"]);
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse()
            .unwrap_or(0)
    }

    /// Headless `forge run` announces a per-task commit; it must actually make it. Up to v1.8.2
    /// the commit carried `--allow-empty=false`, which git rejects (exit 129), so nothing was
    /// committed and the failure was swallowed.
    #[test]
    fn headless_auto_commit_commits_a_changed_file() {
        let dir = scratch_repo("changed");
        std::fs::write(dir.join("hello.txt"), "hello\n").unwrap();
        let task = make_test_task("T-001");

        git_auto_commit_headless(&dir.join(".forge"), &dir, &task, &AgentType::Claude);

        assert_eq!(commit_count(&dir), 1, "the auto-commit made no commit");
        let subject = scratch_git(&dir, &["log", "-1", "--format=%s"]);
        assert_eq!(
            String::from_utf8_lossy(&subject.stdout).trim(),
            "feat(T-001): Test task T-001"
        );
        let status = scratch_git(&dir, &["status", "--porcelain"]);
        assert!(
            status.stdout.is_empty(),
            "the tree should be clean after the commit: {}",
            String::from_utf8_lossy(&status.stdout)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A clean tree makes no commit and reports no error.
    #[test]
    fn auto_commit_on_a_clean_tree_makes_no_commit() {
        let dir = scratch_repo("clean");
        // A copy of a file that a person keeps out of git does not come in under its other name.
        std::fs::write(dir.join("CLAUDE.md.before-forge"), "private\n").unwrap();
        // Nor does the half of one that a stopped forge left behind.
        std::fs::write(dir.join(".CLAUDE.md.0b1c.forge-tmp"), "priv").unwrap();
        std::fs::write(dir.join(".a.tmp"), "a person's own\n").unwrap();
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        assert_eq!(auto_commit(&dir, "chore: first"), AutoCommit::Committed);
        assert_eq!(commit_count(&dir), 1);
        let files = project_git(&dir).arg("ls-files").output().unwrap();
        assert_eq!(String::from_utf8_lossy(&files.stdout), ".a.tmp\na.txt\n");

        assert_eq!(
            auto_commit(&dir, "chore: second"),
            AutoCommit::NothingToCommit
        );
        assert_eq!(commit_count(&dir), 1, "a clean tree must not get a commit");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A commit in the name of a task holds work of that task, not only what forge itself writes.
    #[test]
    fn forges_own_files_alone_make_no_commit() {
        let dir = scratch_repo("own");
        std::fs::create_dir_all(dir.join(".forge")).unwrap();
        let context = |text: &str| {
            crate::adapters::context_file::write(&dir, "CLAUDE.md", text).unwrap();
        };
        let commits = || {
            let (forge_dir, task) = (dir.join(".forge"), make_test_task("T-001"));
            git_auto_commit_headless(&forge_dir, &dir, &task, &AgentType::Claude);
            commit_count(&dir)
        };
        std::fs::write(dir.join(".forge/state.json"), "{}").unwrap();
        context("tasks\n");
        assert_eq!(commits(), 0);
        // A person or an agent wrote this line. It goes in, and forge's files with it.
        let text = std::fs::read_to_string(dir.join("CLAUDE.md")).unwrap();
        std::fs::write(dir.join("CLAUDE.md"), format!("{text}\nMy own rule.\n")).unwrap();
        assert_eq!(commits(), 1);
        context("other tasks\n");
        std::fs::write(dir.join(".forge/plan.md"), "").unwrap();
        assert_eq!(commits(), 1, "only forge's part is new");
        std::fs::write(dir.join("work.txt"), "work").unwrap();
        assert_eq!(commits(), 2);
        std::fs::write(dir.join(".forge-notes"), "").unwrap();
        assert_eq!(commits(), 3, "that is not forge's folder");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A real git failure is reported with git's own stderr, never swallowed.
    #[test]
    fn auto_commit_reports_a_real_git_failure() {
        let dir = scratch_repo("hook");
        let hook = dir.join(".git/hooks/pre-commit");
        std::fs::write(&hook, "#!/bin/sh\necho 'pre-commit says no' >&2\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(dir.join("b.txt"), "b\n").unwrap();

        match auto_commit(&dir, "feat(T-002): refused") {
            AutoCommit::Failed(err) => {
                assert!(
                    err.contains("pre-commit says no"),
                    "stderr not reported: {err}"
                )
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        assert_eq!(commit_count(&dir), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
