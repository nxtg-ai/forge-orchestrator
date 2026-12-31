use crate::adapters::claude::ClaudeAdapter;
use crate::adapters::codex::CodexAdapter;
use crate::adapters::ending::{self, Ending, Heard, Together};
use crate::adapters::gemini::{GeminiAdapter, key_not_used};
use crate::adapters::{ExecutionResult, ToolAdapter};
use crate::cli::run::{
    EXIT_LEFT_TO_OTHERS, EXIT_NOT_DONE, agent_for, claim_wait, exit_code, not_done, say_no_more,
    say_try_again,
};
use crate::core::event::{EventLogger, EventType, ForgeEvent};
use crate::core::file_name::file_in;
use crate::core::reserve::{self, Reserved, Running};
use crate::core::state::StateManager;
use crate::core::task::{AgentType, CompletedBySource, Task, TaskManager, TaskStatus};
use crate::detect;
use colored::Colorize;
use rand::Rng;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// Max retries for transient failures (rate limits, timeouts).
const MAX_RETRIES: usize = 3;

/// Known transient error strings that should trigger a retry.
const TRANSIENT_ERRORS: &[&str] = &[
    "credit balance is too low",
    "rate limit",
    "rate_limit",
    "too many requests",
    "429",
    "timeout",
    "timed out",
    "connection reset",
    "connection refused",
    "ECONNRESET",
    "ECONNREFUSED",
    "ETIMEDOUT",
    "server error",
    "internal server error",
    "500",
    "502",
    "503",
    "overloaded",
    "api_error",
];

/// Rate-limit-specific error signatures (subset of transient errors).
const RATE_LIMIT_ERRORS: &[&str] = &[
    "usage_limit_reached",
    "rate_limit",
    "rate limit",
    "too many requests",
    "no capacity available",
    "overloaded",
    "rate_limit_error",
];

/// Max consecutive rate limits before pausing a provider for a long time.
const MAX_CONSECUTIVE_RATE_LIMITS: u32 = 3;

/// Shared orchestration stats.
struct OrcStats {
    completed: AtomicUsize,
    failed: AtomicUsize,
    retried: AtomicUsize,
    total: usize,
    /// It ended while a task was with somebody else.
    left_to_others: AtomicBool,
    /// The agents of this run, and which tools it found read-only.
    together: Together,
}

/// Per-provider rate limit tracking (in-memory, not persisted).
#[derive(Debug, Default)]
struct ProviderState {
    consecutive_rate_limits: u32,
    paused_until: Option<Instant>,
}

type ProviderTracker = Arc<Mutex<HashMap<AgentType, ProviderState>>>;

/// CEO Mode: loop `execute()` until all tasks are done or permanently stuck.
/// Resets failed tasks between passes (treats them as retryable).
pub async fn execute_loop(project_root: &Path, agent_filter: Option<&str>) -> anyhow::Result<i32> {
    let forge_dir = project_root.join(".forge");
    let mut pass = 0u32;
    let mut asked = None;
    let together = Together::default();
    const MAX_PASSES: u32 = 5;

    loop {
        pass += 1;
        if pass > 1 {
            println!();
            println!(
                "  {} CEO Mode — Pass {}/{}",
                "♻".cyan().bold(),
                pass,
                MAX_PASSES
            );
            println!();
        }

        let code = one_pass(project_root, agent_filter, &mut asked, &together).await?;
        let Some(asked) = &asked else {
            return Ok(code); // it could not even begin
        };
        if code == EXIT_LEFT_TO_OTHERS {
            return Ok(code);
        }

        // Check remaining work
        let task_mgr = TaskManager::new(&forge_dir);
        let mut tasks = task_mgr.list_tasks()?;
        if agent_filter.is_some() {
            tasks.retain(|t| asked.contains(&t.id));
        }
        let pending = tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Pending || t.status == TaskStatus::Blocked)
            .count();
        let failed = tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Failed)
            .count();
        let total_remaining = pending + failed;

        if total_remaining == 0 {
            println!(
                "\n  {} CEO Mode: All tasks complete. Ship it.",
                "✓".green().bold()
            );
            return Ok(0);
        }

        // Another pass would cost the same and end the same for these.
        let hopeless = |t: &&Task| {
            together.was_refused(&t.id) || together.would_be_refused(project_root, t, &agent_for(t))
        };
        let done: Vec<String> = task_mgr.get_completed_task_ids()?;
        let helps = |t: &&Task| match t.status {
            TaskStatus::Completed => false,
            TaskStatus::Failed => !hopeless(t),
            _ => !hopeless(t) && !t.is_blocked(&done),
        };
        if tasks.iter().any(|t| hopeless(&t)) && !tasks.iter().any(|t| helps(&t)) {
            println!(
                "\n  {} CEO Mode: no further pass, a tool was refused what its task needs. {} tasks remain.",
                "!".yellow(),
                total_remaining
            );
            say_try_again(&tasks);
            return Ok(code);
        }

        if pass >= MAX_PASSES {
            println!(
                "\n  {} CEO Mode: {} tasks remain after {} passes. Manual review needed.",
                "!".yellow(),
                total_remaining,
                MAX_PASSES
            );
            say_try_again(&tasks);
            return Ok(code);
        }

        // Reset failed tasks for retry in next pass
        let failed = tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Failed && !hopeless(t))
            .count();
        if failed > 0 {
            println!(
                "\n  {} Resetting {} failed tasks for retry...",
                "↻".yellow(),
                failed
            );
            for task in &tasks {
                if task.status == TaskStatus::Failed && !hopeless(&task) {
                    let mut updated = task.clone();
                    updated.status = TaskStatus::Pending;
                    updated.updated_at = chrono::Utc::now();
                    task_mgr.update_task(&updated)?;
                }
            }
        }

        // Wait before next pass
        println!("\n  {} Waiting 30s before next pass...\n", "⏳".dimmed());
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    }
}

/// Autonomous orchestration — runs all tasks respecting dependencies,
/// one task per agent type, with retry, progress tracking, and auto-sync.
/// Returns the exit code, see [`exit_code`].
pub async fn execute(project_root: &Path, agent_filter: Option<&str>) -> anyhow::Result<i32> {
    let mut asked = None;
    let code = one_pass(project_root, agent_filter, &mut asked, &Together::default()).await?;
    if let Some(asked) = &asked {
        let tasks = TaskManager::new(project_root.join(".forge")).list_tasks()?;
        let ours = |t: &&Task| agent_filter.is_none() || asked.contains(&t.id);
        say_try_again(tasks.iter().filter(ours));
    }
    Ok(code)
}

/// `asked` keeps the tasks it was asked for with `--agent`: those this agent has in the first pass, also
/// when another agent takes one later.
async fn one_pass(
    project_root: &Path,
    agent_filter: Option<&str>,
    asked: &mut Option<HashSet<String>>,
    together: &Together,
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

    let start_time = Instant::now();

    // ── Header ──────────────────────────────────────────────────
    println!();
    println!(
        "  {}",
        "╔══════════════════════════════════════════════╗".bright_cyan()
    );
    println!(
        "  {}  {}  {}",
        "║".bright_cyan(),
        "FORGE — Autonomous Orchestration".bold().white(),
        "       ║".bright_cyan()
    );
    println!(
        "  {}",
        "╚══════════════════════════════════════════════╝".bright_cyan()
    );
    println!();

    // ── Detect agents ───────────────────────────────────────────
    let detected = detect::detect_tools();
    let available_agents: Vec<AgentType> = detected
        .iter()
        .filter(|t| t.available)
        .map(|t| t.agent_type.clone())
        .collect();

    if available_agents.is_empty() {
        println!(
            "  {} No AI tools detected. Install claude, codex, or agy (Antigravity CLI).",
            "✗".red()
        );
        return Ok(EXIT_NOT_DONE);
    }

    let target_agents: Vec<AgentType> = if let Some(filter) = agent_filter {
        let agent: AgentType = filter.parse()?;
        if !available_agents.contains(&agent) {
            println!(
                "  {} Agent '{}' is not installed on this machine.",
                "✗".red(),
                filter
            );
            return Ok(EXIT_NOT_DONE);
        }
        vec![agent]
    } else {
        available_agents.clone()
    };

    // ── Load scheduler config ────────────────────────────────────
    let state_mgr = StateManager::new(&forge_dir);
    let state = state_mgr.load()?;
    let scheduler = state.scheduler.clone();

    // Show pacing info
    for agent in &target_agents {
        let agent_name = agent.to_string().to_lowercase();
        let auth = state
            .agent_auth
            .get(&agent_name)
            .cloned()
            .unwrap_or_else(|| "subscription".to_string());
        if auth == "subscription" {
            println!(
                "  {} {:<8} subscription mode — pacing {}-{}s between tasks",
                "⏱".dimmed(),
                agent_name,
                scheduler.pacing_min_secs,
                scheduler.pacing_max_secs,
            );
        } else {
            println!(
                "  {} {:<8} API mode — full speed",
                "⚡".dimmed(),
                agent_name,
            );
        }
    }
    if scheduler.rotation {
        println!(
            "  {} Provider rotation: {}",
            "↻".dimmed(),
            "enabled".green()
        );
    }
    println!();

    // ── Task inventory ──────────────────────────────────────────
    let running = Arc::new(Running::start(&forge_dir)?);
    // Tasks that a forge left behind when it ended.
    state_mgr.free_left_behind()?;
    let task_mgr = TaskManager::new(&forge_dir);
    let tasks = task_mgr.list_tasks()?;
    let asked_ids = asked.get_or_insert_with(|| {
        tasks
            .iter()
            .filter(|t| {
                t.assigned_to
                    .as_ref()
                    .is_some_and(|a| target_agents.contains(a))
            })
            .map(|t| t.id.clone())
            .collect()
    });
    let total = tasks.len();
    let already_done = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Completed)
        .count();

    // Count tasks per agent
    for agent in &target_agents {
        let count = tasks
            .iter()
            .filter(|t| t.assigned_to.as_ref() == Some(agent))
            .count();
        let done = tasks
            .iter()
            .filter(|t| t.assigned_to.as_ref() == Some(agent) && t.status == TaskStatus::Completed)
            .count();
        println!(
            "  {} {:<8} {} tasks ({} done)",
            "●".green(),
            agent.to_string(),
            count,
            done
        );
    }
    println!();

    print_progress(already_done, total);
    if target_agents.len() > 1
        && let Some(silent) = reserve::without_files(&tasks)
    {
        println!("  {} {silent}", "!".yellow());
    }

    let ahead = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Pending)
        .filter_map(|t| Some((t, t.assigned_to.clone()?)))
        .filter(|(_, agent)| target_agents.contains(agent));
    for line in ending::read_only_ahead(project_root, ahead) {
        println!("  {} {line}", "!".yellow());
    }

    if total == already_done {
        println!("\n  {} All tasks already complete!", "✓".green().bold());
        return Ok(0);
    }

    // ── Shared stats ────────────────────────────────────────────
    let stats = Arc::new(OrcStats {
        completed: AtomicUsize::new(already_done),
        failed: AtomicUsize::new(0),
        retried: AtomicUsize::new(0),
        total,
        left_to_others: AtomicBool::new(false),
        together: together.clone(),
    });

    // ── Provider tracker (rate limit state) ──────────────────────
    let provider_tracker: ProviderTracker = Arc::new(Mutex::new(HashMap::new()));

    // ── Run orchestration ───────────────────────────────────────
    let lock = Arc::new(Mutex::new(()));
    let scheduler = Arc::new(scheduler);

    if target_agents.len() == 1 {
        run_agent_loop(
            project_root,
            &forge_dir,
            &target_agents[0],
            &lock,
            &stats,
            &provider_tracker,
            &scheduler,
            &running,
        )
        .await?;
    } else {
        run_parallel(
            project_root,
            &forge_dir,
            &target_agents,
            &stats,
            &provider_tracker,
            &scheduler,
            &running,
        )
        .await?;
    }

    // ── Final report ────────────────────────────────────────────
    let elapsed = start_time.elapsed();
    let tasks = task_mgr.list_tasks()?;
    let final_completed = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Completed)
        .count();
    let final_failed = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Failed)
        .count();
    let retries = stats.retried.load(Ordering::Relaxed);

    println!();
    println!(
        "  {}",
        "╔══════════════════════════════════════════════╗".bright_cyan()
    );
    println!(
        "  {}  {}  {}",
        "║".bright_cyan(),
        "Orchestration Complete".bold().white(),
        "                ║".bright_cyan()
    );
    println!(
        "  {}",
        "╚══════════════════════════════════════════════╝".bright_cyan()
    );
    println!();

    println!(
        "  {} {}/{} tasks completed",
        if final_failed == 0 {
            "✓".green()
        } else {
            "!".yellow()
        },
        final_completed,
        total
    );
    if final_failed > 0 {
        println!("  {} {} tasks failed", "✗".red(), final_failed);
    }
    if retries > 0 {
        println!(
            "  {} {} transient retries (recovered)",
            "↻".yellow(),
            retries
        );
    }
    println!(
        "  {} Total time: {}",
        "⏱".dimmed(),
        format_duration(elapsed)
    );

    // Per-agent summary
    println!();
    for agent in &target_agents {
        let agent_completed = tasks
            .iter()
            .filter(|t| t.assigned_to.as_ref() == Some(agent) && t.status == TaskStatus::Completed)
            .count();
        let agent_failed = tasks
            .iter()
            .filter(|t| t.assigned_to.as_ref() == Some(agent) && t.status == TaskStatus::Failed)
            .count();
        let agent_total = tasks
            .iter()
            .filter(|t| t.assigned_to.as_ref() == Some(agent))
            .count();

        let bar = if agent_total > 0 {
            let pct = (agent_completed as f64 / agent_total as f64 * 100.0) as usize;
            format!("{}%", pct)
        } else {
            "—".into()
        };

        println!(
            "  {:<8} {} done, {} failed  [{}]",
            format!("[{}]", agent).cyan(),
            agent_completed.to_string().green(),
            if agent_failed > 0 {
                agent_failed.to_string().red().to_string()
            } else {
                "0".dimmed().to_string()
            },
            bar
        );
    }

    // List failed tasks
    let failed_tasks: Vec<_> = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Failed)
        .collect();
    if !failed_tasks.is_empty() {
        println!();
        println!("  {} Failed tasks:", "✗".red());
        for t in &failed_tasks {
            println!("    {} {}: {}", "·".dimmed(), t.id, t.title.dimmed());
            if let Ok(result_path) = file_in(&forge_dir.join("results"), &t.id, "txt")
                && result_path.exists()
            {
                println!(
                    "      {} {}",
                    "→".dimmed(),
                    result_path.display().to_string().dimmed()
                );
            }
        }
    }

    // ── Auto-sync ───────────────────────────────────────────────
    println!();
    print!("  {} Syncing state...", "↻".cyan());
    if let Err(e) = crate::cli::sync::execute(project_root) {
        println!(" {}", format!("failed: {e}").red());
    } else {
        println!(" {}", "done".green());
    }

    println!();

    let asked = tasks
        .iter()
        .filter(|t| agent_filter.is_none() || asked_ids.contains(&t.id));
    // Also when this run had nothing to wait for: not everything is done.
    let with_others = asked
        .clone()
        .any(|t| matches!(t.status, TaskStatus::Assigned | TaskStatus::InProgress));
    let left = with_others || stats.left_to_others.load(Ordering::Relaxed);
    Ok(exit_code(asked, left))
}

/// Print a progress bar.
fn print_progress(done: usize, total: usize) {
    let width = 30;
    let pct = if total > 0 {
        done as f64 / total as f64
    } else {
        0.0
    };
    let filled = (pct * width as f64) as usize;
    let empty = width - filled;

    let bar = format!(
        "{}{}",
        "█".repeat(filled).green(),
        "░".repeat(empty).dimmed()
    );
    println!("  [{}] {}/{} ({:.0}%)", bar, done, total, pct * 100.0);
    println!();
}

/// Format a Duration as human-readable.
fn format_duration(d: std::time::Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        format!("{}s", secs)
    } else if secs < 3600 {
        format!("{}m {}s", secs / 60, secs % 60)
    } else {
        format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
    }
}

/// Check if an error output looks transient (retryable).
fn is_transient_error(output: &str) -> bool {
    let lower = output.to_lowercase();
    TRANSIENT_ERRORS.iter().any(|e| lower.contains(e))
}

/// DX-034: Detect if an error is specifically a rate limit (not just any transient error).
fn is_rate_limit_error(output: &str) -> bool {
    let lower = output.to_lowercase();
    RATE_LIMIT_ERRORS.iter().any(|e| lower.contains(e))
        || (lower.contains("429")
            && (lower.contains("capacity") || lower.contains("limit") || lower.contains("quota")))
}

/// Run multiple agents in parallel, each managing its own task queue.
async fn run_parallel(
    project_root: &Path,
    forge_dir: &Path,
    agents: &[AgentType],
    stats: &Arc<OrcStats>,
    provider_tracker: &ProviderTracker,
    scheduler: &Arc<crate::core::state::SchedulerConfig>,
    running: &Arc<Running>,
) -> anyhow::Result<()> {
    let project_root = project_root.to_path_buf();
    let forge_dir = forge_dir.to_path_buf();
    let lock = Arc::new(Mutex::new(()));

    let handles: Vec<_> = agents
        .iter()
        .map(|agent| {
            let pr = project_root.clone();
            let fd = forge_dir.clone();
            let agent = agent.clone();
            let lock = Arc::clone(&lock);
            let stats = Arc::clone(stats);
            let tracker = Arc::clone(provider_tracker);
            let sched = Arc::clone(scheduler);
            let running = Arc::clone(running);

            tokio::spawn(async move {
                run_agent_loop(&pr, &fd, &agent, &lock, &stats, &tracker, &sched, &running).await
            })
        })
        .collect();

    let mut errors = Vec::new();
    for handle in handles {
        match handle.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => errors.push(e.to_string()),
            Err(e) => errors.push(format!("Agent task panicked: {e}")),
        }
    }

    if !errors.is_empty() {
        eprintln!();
        for err in &errors {
            eprintln!("  {} {}", "Error:".red(), err);
        }
    }

    Ok(())
}

/// Agent loop with pacing, rate limit detection, backoff, and rotation.
#[allow(clippy::too_many_arguments)]
async fn run_agent_loop(
    project_root: &Path,
    forge_dir: &Path,
    agent: &AgentType,
    lock: &Arc<Mutex<()>>,
    stats: &Arc<OrcStats>,
    provider_tracker: &ProviderTracker,
    scheduler: &Arc<crate::core::state::SchedulerConfig>,
    running: &Running,
) -> anyhow::Result<()> {
    let tag = format!("[{}]", agent).cyan();
    // Since when this agent has nothing to start, and nobody works on a task.
    let mut idle_since: Option<Instant> = None;
    let mut said_waiting: Option<Instant> = None;
    let mut said: HashMap<String, String> = HashMap::new();

    // DX-033: Get auth mode for this agent (determines pacing)
    let auth_mode = {
        let state_mgr = StateManager::new(forge_dir);
        let agent_name = agent.to_string().to_lowercase();
        state_mgr
            .get_agent_auth(&agent_name)
            .unwrap_or_else(|_| "subscription".to_string())
    };

    loop {
        // DX-035: Check if this provider is paused (rate limited)
        {
            let tracker = provider_tracker.lock().await;
            if let Some(state) = tracker.get(agent)
                && let Some(paused_until) = state.paused_until
                && Instant::now() < paused_until
            {
                let remaining = paused_until - Instant::now();
                println!(
                    "  {tag} {} Provider rate-limited, resuming in {}s...",
                    "⏸".yellow(),
                    remaining.as_secs()
                );
                drop(tracker);
                tokio::time::sleep(remaining).await;
                continue;
            }
        }

        // Take the next task of this agent whose files are free: checked and reserved in one step
        let next = {
            let _guard = lock.lock().await;
            take_next_task(forge_dir, agent, running, |t| {
                stats.together.would_be_refused(project_root, t, agent)
            })?
        };
        for (task_id, waits) in next.waiting {
            if said.get(&task_id) != Some(&waits) {
                let id = reserve::shown(&task_id);
                println!("  {tag} {} {id} waits for {waits}", "⏳".yellow());
                said.insert(task_id, waits);
            }
        }

        let task = match next.task {
            Some(t) => {
                idle_since = None;
                said_waiting = None;
                t
            }
            None => {
                // One look, which also takes over what a forge that ended has left. Everything below
                // goes by it: a task that ends in the meantime is for the next look.
                let look = StateManager::new(forge_dir).look()?;
                let tasks = &look.tasks;
                let refused = |t: &Task| {
                    stats
                        .together
                        .would_be_refused(project_root, t, &agent_for(t))
                };
                let mine = |t: &Task| t.assigned_to.as_ref() == Some(agent) && !refused(t);
                let my_remaining = tasks
                    .iter()
                    .filter(|t| {
                        mine(t)
                            && (t.status == TaskStatus::Pending || t.status == TaskStatus::Blocked)
                    })
                    .count();
                let not_started: Vec<_> = tasks
                    .iter()
                    .filter(|t| t.status == TaskStatus::Pending)
                    .filter(|t| t.assigned_to.as_ref() == Some(agent) && refused(t))
                    .map(|t| reserve::shown(&t.id))
                    .collect();

                if my_remaining == 0 && !not_started.is_empty() {
                    println!(
                        "  {tag} {} not started, because {agent} is read-only: {}",
                        "!".yellow(),
                        not_started.join(", ")
                    );
                    break;
                }
                if my_remaining == 0 {
                    println!("  {tag} {} Nothing left for this agent.", "✓".green());
                    break;
                }

                if look.can_start(mine) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }

                // Once a minute, to reduce noise
                if said_waiting.is_none_or(|at| at.elapsed() >= Duration::from_secs(60)) {
                    said_waiting = Some(Instant::now());
                    println!(
                        "  {tag} {} {my_remaining} tasks waiting for other tasks...",
                        "⏳".dimmed(),
                    );
                }

                // Smart timeout: only give up if NO progress is being made globally.
                let total_finished =
                    stats.completed.load(Ordering::Relaxed) + stats.failed.load(Ordering::Relaxed);
                // Another agent of this run comes to its end, and may then start what this one needs.
                let we_work = look.locks.values().any(|lock| running.has(lock));
                let way = look.in_the_way(mine);
                // Of any agent: what it finishes can free one of ours.
                let can_start = look.can_start(|t| !refused(t));
                let limit = if way.claims.is_empty() {
                    Duration::from_secs(300)
                } else {
                    claim_wait()
                };

                if we_work || way.forge {
                    idle_since = None;
                } else if total_finished >= stats.total {
                    // Everything is either done or failed — nothing left to unblock us
                    println!(
                        "  {tag} {} All other tasks finished but dependencies not met.",
                        "!".yellow()
                    );
                    break;
                } else if way.claims.is_empty() && !can_start {
                    println!(
                        "  {tag} {} {my_remaining} tasks cannot start: a task they need failed.",
                        "!".yellow()
                    );
                    break;
                } else if idle_since.get_or_insert_with(Instant::now).elapsed() >= limit {
                    if way.claims.is_empty() {
                        println!(
                            "  {tag} {} No progress detected for 5 minutes. Stopping.",
                            "!".yellow()
                        );
                    }
                    for id in &way.claims {
                        stats.left_to_others.store(true, Ordering::Relaxed);
                        println!(
                            "  {tag} {} {id} is claimed through MCP and not finished. Stopping. Give it back with: forge sync --give-back {id}",
                            "!".yellow(),
                        );
                    }
                    break;
                }

                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        let mut taken = Taken {
            forge_dir,
            running,
            task: Some(&task),
        };

        println!("  {tag} {} {} {}", "→".cyan(), task.id.bold(), task.title);

        // ── Execute with retry ──────────────────────────────────
        let started = Instant::now();
        let mut attempt = 0;
        let mut last_output;
        let mut success = false;
        let mut hit_rate_limit = false;
        let mut not_completed = None;

        loop {
            attempt += 1;
            let result = execute_task(&task, agent, project_root, running, &stats.together).await;
            let elapsed = started.elapsed();
            let ending = match &result {
                Ok((output, heard)) if output.success => {
                    let together = &stats.together;
                    Some(together.judge(project_root, &task, heard, Some(running)))
                }
                _ => {
                    stats.together.forget(&task.id);
                    None
                }
            };

            if let Ok((output, _)) = &result {
                save_result(forge_dir, &task.id, &output.output).ok();
            }

            if let Some(Ending::NotDone { why, read_only }) = ending {
                let _guard = lock.lock().await;
                fail_task(forge_dir, &task, running)?;
                stats.failed.fetch_add(1, Ordering::Relaxed);
                println!("  {tag} {} {} not completed: {why}", "✗".red(), task.id);
                say_no_more(agent, read_only);
                not_completed = Some(why);
                break;
            }

            match result {
                Ok(_) if ending.is_some() => {
                    // Not held while it waits for the provider tracker below: the rate limit branch
                    // takes the two the other way round.
                    {
                        let _guard = lock.lock().await;
                        complete_task(forge_dir, &task, agent, running)?;
                    }
                    let done = stats.completed.fetch_add(1, Ordering::Relaxed) + 1;
                    println!(
                        "  {tag} {} {} ({}) [{}/{}]",
                        "✓".green(),
                        task.id.bold(),
                        format_duration(elapsed).dimmed(),
                        done,
                        stats.total
                    );
                    if let Some(note) = ending.as_ref().and_then(Ending::note) {
                        println!("  {tag} {} {note}", "!".yellow());
                    }
                    if ending == Some(Ending::Empty) {
                        println!(
                            "  {tag} {} {} completed, but no file changed",
                            "!".yellow(),
                            task.id
                        );
                    }
                    success = true;

                    // Reset consecutive rate limits on success
                    {
                        let mut tracker = provider_tracker.lock().await;
                        if let Some(state) = tracker.get_mut(agent) {
                            state.consecutive_rate_limits = 0;
                            state.paused_until = None;
                        }
                    }

                    break;
                }
                Ok((output, _)) => {
                    last_output = output.output.clone();

                    // DX-034: Check if this is specifically a rate limit error
                    if is_rate_limit_error(&last_output) {
                        hit_rate_limit = true;
                        break;
                    }

                    // Check if retryable (non-rate-limit transient error)
                    if attempt < MAX_RETRIES && is_transient_error(&last_output) {
                        let backoff = std::time::Duration::from_secs(10 * attempt as u64);
                        stats.retried.fetch_add(1, Ordering::Relaxed);
                        println!(
                            "  {tag} {} {} transient error, retry {}/{} in {}s...",
                            "↻".yellow(),
                            task.id,
                            attempt,
                            MAX_RETRIES,
                            backoff.as_secs()
                        );

                        // Reset task to in_progress for retry
                        {
                            let _guard = lock.lock().await;
                            let task_mgr = TaskManager::new(forge_dir);
                            let mut updated = task.clone();
                            updated.status = TaskStatus::InProgress;
                            updated.updated_at = chrono::Utc::now();
                            task_mgr.update_task(&updated)?;
                        }

                        tokio::time::sleep(backoff).await;
                        continue;
                    }

                    // Permanent failure
                    let _guard = lock.lock().await;
                    fail_task(forge_dir, &task, running)?;
                    stats.failed.fetch_add(1, Ordering::Relaxed);
                    let snippet = last_output.lines().next().unwrap_or("unknown error");
                    let snippet = truncate_safe(snippet, 60);
                    println!(
                        "  {tag} {} {} failed: {} ({})",
                        "✗".red(),
                        task.id,
                        snippet.dimmed(),
                        format_duration(elapsed).dimmed()
                    );
                    if let Some(key) = key_not_used(project_root, agent) {
                        println!("  {tag} {} {key}", "!".yellow());
                    }
                    break;
                }
                Err(e) => {
                    let err_str = e.to_string();

                    // Check for rate limit in error
                    if is_rate_limit_error(&err_str) {
                        last_output = err_str;
                        save_result(forge_dir, &task.id, &last_output).ok();
                        hit_rate_limit = true;
                        break;
                    }

                    if attempt < MAX_RETRIES && is_transient_error(&err_str) {
                        let backoff = std::time::Duration::from_secs(10 * attempt as u64);
                        stats.retried.fetch_add(1, Ordering::Relaxed);
                        println!(
                            "  {tag} {} {} error, retry {}/{} in {}s...",
                            "↻".yellow(),
                            task.id,
                            attempt,
                            MAX_RETRIES,
                            backoff.as_secs()
                        );
                        tokio::time::sleep(backoff).await;
                        continue;
                    }

                    let _guard = lock.lock().await;
                    fail_task(forge_dir, &task, running)?;
                    stats.failed.fetch_add(1, Ordering::Relaxed);
                    println!(
                        "  {tag} {} {} error: {} ({})",
                        "✗".red(),
                        task.id,
                        e,
                        format_duration(started.elapsed()).dimmed()
                    );
                    break;
                }
            }
        }

        // DX-034/035: Handle rate limit — DON'T fail the task, pause the provider
        if hit_rate_limit {
            let mut tracker = provider_tracker.lock().await;
            let pstate = tracker.entry(agent.clone()).or_default();
            pstate.consecutive_rate_limits += 1;

            // DX-035: Exponential backoff — 60s, 120s, 240s, 480s, 600s max
            let backoff_secs = std::cmp::min(
                60 * 2u64.pow(pstate.consecutive_rate_limits.saturating_sub(1)),
                600,
            );

            // Reset task to pending so it can be retried later. Its files are free until then.
            {
                let _guard = lock.lock().await;
                let again = |t: &mut Task| t.status = TaskStatus::Pending;
                StateManager::new(forge_dir).end(&task.id, Some(running), again)?;
            }
            taken.task = None;

            if pstate.consecutive_rate_limits >= MAX_CONSECUTIVE_RATE_LIMITS {
                // Long pause — 30 minutes
                pstate.paused_until = Some(Instant::now() + Duration::from_secs(1800));
                println!(
                    "  {tag} {} {} rate limited ({} consecutive). Pausing provider for 30 minutes.",
                    "⛔".red(),
                    task.id,
                    pstate.consecutive_rate_limits,
                );

                // DX-036: Provider rotation — reassign remaining tasks if enabled
                if scheduler.rotation {
                    drop(tracker);
                    let reassigned = rotate_tasks(forge_dir, agent, provider_tracker).await;
                    if reassigned > 0 {
                        println!(
                            "  {tag} {} Rotated {} tasks to available providers.",
                            "↻".cyan(),
                            reassigned,
                        );
                    } else {
                        println!(
                            "  {tag} {} No available providers for rotation.",
                            "!".yellow(),
                        );
                    }
                } else {
                    drop(tracker);
                    println!(
                        "  {tag} {} Enable rotation: forge config scheduler.rotation enabled",
                        "💡".dimmed(),
                    );
                }
            } else {
                pstate.paused_until = Some(Instant::now() + Duration::from_secs(backoff_secs));
                println!(
                    "  {tag} {} {} rate limited. Pausing provider for {}s (attempt {}/{}).",
                    "⏸".yellow(),
                    task.id,
                    backoff_secs,
                    pstate.consecutive_rate_limits,
                    MAX_CONSECUTIVE_RATE_LIMITS,
                );
                drop(tracker);
            }

            // Don't immediately retry — go back to top of loop where pause check happens
            continue;
        }

        taken.task = None;
        if !success {
            // Log the failure event
            let event_logger = EventLogger::new(forge_dir);
            event_logger
                .log(
                    &ForgeEvent::new(
                        EventType::TaskFailed,
                        match not_completed {
                            Some(why) => format!("Task {} not completed: {why}", task.id),
                            None => format!(
                                "Task {} failed after {} attempts by {agent}",
                                task.id, attempt
                            ),
                        },
                    )
                    .with_task(&task.id)
                    .with_agent(agent.clone()),
                )
                .ok();
        }

        // DX-033: Subscription pacing — random delay between tasks, so not behind the last one
        let is_over = || {
            StateManager::new(forge_dir).look().map(|look| {
                look.is_over_without(|t| {
                    stats
                        .together
                        .would_be_refused(project_root, t, &agent_for(t))
                })
            })
        };
        if success && auth_mode == "subscription" && !is_over()? {
            let delay =
                rand::rng().random_range(scheduler.pacing_min_secs..=scheduler.pacing_max_secs);
            println!(
                "  {tag} {} Subscription pacing: waiting {}s before next task...",
                "⏳".dimmed(),
                delay,
            );
            // The others can come to the end of the plan in the meantime.
            let next = Instant::now() + Duration::from_secs(delay);
            while Instant::now() < next && !is_over()? {
                let left = next - Instant::now();
                tokio::time::sleep(left.min(Duration::from_secs(1))).await;
            }
        }
    }

    Ok(())
}

/// DX-036: Rotate pending tasks from a paused provider to available providers.
/// Returns the number of tasks reassigned.
async fn rotate_tasks(
    forge_dir: &Path,
    paused_agent: &AgentType,
    provider_tracker: &ProviderTracker,
) -> usize {
    let task_mgr = TaskManager::new(forge_dir);
    let tasks = match task_mgr.list_tasks() {
        Ok(t) => t,
        Err(_) => return 0,
    };

    // Find pending tasks assigned to the paused provider
    let pending_for_paused: Vec<_> = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Pending && t.assigned_to.as_ref() == Some(paused_agent))
        .collect();

    if pending_for_paused.is_empty() {
        return 0;
    }

    // Find available providers (not paused)
    let tracker = provider_tracker.lock().await;
    let all_agents = [AgentType::Claude, AgentType::Codex, AgentType::Gemini];
    let available: Vec<_> = all_agents
        .iter()
        .filter(|a| {
            *a != paused_agent
                && tracker
                    .get(a)
                    .and_then(|s| s.paused_until)
                    .is_none_or(|until| Instant::now() >= until)
        })
        .collect();
    drop(tracker);

    if available.is_empty() {
        return 0;
    }

    // Round-robin reassignment
    let mut reassigned = 0;
    for (i, task) in pending_for_paused.iter().enumerate() {
        let target = available[i % available.len()];
        // Somebody may have started or claimed it since the list was read.
        let moved = StateManager::new(forge_dir).change_free(&task.id, |t| {
            let waits =
                t.status == TaskStatus::Pending && t.assigned_to.as_ref() == Some(paused_agent);
            if waits {
                t.assigned_to = Some(target.clone());
            }
            waits
        });
        if moved.unwrap_or(false) {
            reassigned += 1;
        }
    }

    reassigned
}

/// UTF-8 safe truncation.
fn truncate_safe(s: &str, max: usize) -> &str {
    if s.chars().count() <= max {
        s
    } else {
        let end = s.char_indices().nth(max).map(|(i, _)| i).unwrap_or(s.len());
        &s[..end]
    }
}

/// A task this agent works on. When the work ends in an error or a panic that nobody handles, the
/// task fails and its files are free, so the other agents do not wait for it.
struct Taken<'a> {
    forge_dir: &'a Path,
    running: &'a Running,
    task: Option<&'a Task>,
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        if let Some(task) = self.task {
            fail_task(self.forge_dir, task, self.running).ok();
        }
    }
}

/// The next task of an agent, or the ones that wait for files and what each waits for.
#[derive(Default)]
struct Next {
    task: Option<Task>,
    waiting: Vec<(String, String)>,
}

/// Take the next available task for a specific agent. One whose files are held is passed over.
fn take_next_task(
    forge_dir: &Path,
    agent: &AgentType,
    running: &Running,
    left_out: impl Fn(&Task) -> bool,
) -> anyhow::Result<Next> {
    let task_mgr = TaskManager::new(forge_dir);
    let state_mgr = StateManager::new(forge_dir);
    let completed = task_mgr.get_completed_task_ids()?;
    let mut next = Next::default();

    for task in task_mgr.list_tasks()?.into_iter().filter(|t| {
        t.status == TaskStatus::Pending
            && t.assigned_to.as_ref() == Some(agent)
            && !t.is_blocked(&completed)
            && !left_out(t)
    }) {
        match state_mgr.reserve(&task.id, agent, Some(running), false)? {
            Reserved::Yes(task) => {
                // Without a log entry it still runs: it is reserved, and must come to its end.
                EventLogger::new(forge_dir)
                    .log(
                        &ForgeEvent::new(
                            EventType::TaskStarted,
                            format!("Task {} claimed by {agent}", task.id),
                        )
                        .with_task(&task.id)
                        .with_agent(agent.clone()),
                    )
                    .ok();
                next.task = Some(*task);
                break;
            }
            Reserved::Held(held) => next.waiting.push((task.id, reserve::waits_for(&held))),
            Reserved::NotPending(_) => {}
        }
    }
    Ok(next)
}

/// Mark a task as completed — update status, unlock files.
fn complete_task(
    forge_dir: &Path,
    task: &Task,
    agent: &AgentType,
    running: &Running,
) -> anyhow::Result<()> {
    let state_mgr = StateManager::new(forge_dir);
    let event_logger = EventLogger::new(forge_dir);

    state_mgr.end(&task.id, Some(running), |t| {
        t.status = TaskStatus::Completed;
        t.completed_at = Some(chrono::Utc::now());
        t.completed_by = Some(agent.clone());
        t.completed_by_source = Some(CompletedBySource::Engine);
    })?;

    // The task is done and its files are free, with or without a log entry.
    event_logger
        .log(
            &ForgeEvent::new(
                EventType::TaskCompleted,
                format!("Task {} completed by {agent}", task.id),
            )
            .with_task(&task.id)
            .with_agent(agent.clone()),
        )
        .ok();

    Ok(())
}

/// Mark a task as failed.
fn fail_task(forge_dir: &Path, task: &Task, running: &Running) -> anyhow::Result<()> {
    let fail = not_done;
    StateManager::new(forge_dir).end(&task.id, Some(running), fail)?;
    Ok(())
}

/// Save task output to .forge/results/
fn save_result(forge_dir: &Path, task_id: &str, output: &str) -> anyhow::Result<()> {
    let results_dir = PathBuf::from(forge_dir).join("results");
    std::fs::create_dir_all(&results_dir)?;
    std::fs::write(file_in(&results_dir, task_id, "txt")?, output)?;
    Ok(())
}

/// Execute a task via the appropriate CLI adapter (async).
async fn execute_task(
    task: &Task,
    agent: &AgentType,
    project_root: &Path,
    running: &Running,
    together: &Together,
) -> anyhow::Result<(ExecutionResult, Heard)> {
    let (auth_mode, permissions) =
        crate::consent::agent_settings(project_root, &agent.to_string())?;

    let mut cmd = match agent {
        AgentType::Claude => {
            ClaudeAdapter.build_command(task, project_root, &auth_mode, &permissions)
        }
        AgentType::Codex => {
            CodexAdapter.build_command(task, project_root, &auth_mode, &permissions)
        }
        AgentType::Gemini => {
            GeminiAdapter.build_command(task, project_root, &auth_mode, &permissions)
        }
        AgentType::Any => ClaudeAdapter.build_command(task, project_root, &auth_mode, &permissions),
    };

    running.hand_to(&mut cmd);
    together.begin(project_root, task, agent, &permissions);
    ending::run(cmd, agent).await
}

/// DX-038: Check if Claude is in subscription mode and return warning text if so.
/// Returns `Some(warning_string)` if risk is detected, `None` if safe.
pub fn load_state_for_risk_check(forge_dir: &Path) -> Option<String> {
    let state_mgr = StateManager::new(forge_dir);
    let state = state_mgr.load().ok()?;
    let has_claude_sub = state
        .agent_auth
        .get("claude")
        .map(|v| v == "subscription")
        .unwrap_or(true);
    if has_claude_sub {
        Some(
            "\n\
             \x20 \u{26A0}\u{26A0}\u{26A0}  SUBSCRIPTION RISK DETECTED  \u{26A0}\u{26A0}\u{26A0}\n\
             \n\
             \x20 Claude is configured to use subscription auth.\n\
             \x20 Anthropic ACTIVELY BLOCKS third-party CLI orchestration\n\
             \x20 and has BANNED accounts for this pattern.\n\
             \n\
             \x20 Options:\n\
             \x20   1. Switch to API mode (RECOMMENDED):\n\
             \x20      forge config claude.auth api\n\
             \n\
             \x20   2. Accept the risk:\n\
             \x20      forge start --i-accept-subscription-risk\n\
             \n\
             \x20 See: docs/research/cli-subscription-gating-analysis.md"
                .to_string(),
        )
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_result_takes_a_plain_task_id() {
        let tmp = tempfile::TempDir::new().unwrap();
        save_result(tmp.path(), "T-001", "out").unwrap();
        assert!(tmp.path().join("results/T-001.txt").exists());
        assert!(save_result(tmp.path(), "../x", "out").is_err());
        assert!(!tmp.path().join("x.txt").exists());
    }

    #[test]
    fn test_complete_task_records_engine_agent() {
        let dir = tempfile::tempdir().unwrap();
        let task_mgr = TaskManager::new(dir.path());
        let task = Task::new("T-001", "Feature", "desc");
        task_mgr.create_task(&task).unwrap();

        let running = Running::start(dir.path()).unwrap();
        complete_task(dir.path(), &task, &AgentType::Codex, &running).unwrap();

        let done = task_mgr.get_task("T-001").unwrap();
        assert_eq!(done.status, TaskStatus::Completed);
        assert_eq!(done.completed_by, Some(AgentType::Codex));
        assert_eq!(done.completed_by_source, Some(CompletedBySource::Engine));
    }
}
