use crate::adapters::claude::ClaudeAdapter;
use crate::adapters::codex::CodexAdapter;
use crate::adapters::context_file;
use crate::adapters::gemini::{self, GeminiAdapter};
use crate::core::event::{EventLogger, EventType, ForgeEvent};
use crate::core::file_name::project_file;
use crate::core::state::{StateManager, TaskSummary};
use crate::core::task::{AgentType, TaskManager, TaskStatus};
use colored::Colorize;
use std::path::Path;
use std::sync::Mutex;

/// `forge sync --give-back <task>`: a task claimed through MCP that nobody will finish is pending
/// again and its files are free. Only on the user's word: forge cannot see whether the agent works.
pub fn give_back(project_root: &Path, task_id: &str) -> anyhow::Result<()> {
    StateManager::new(project_root.join(".forge")).give_back(task_id)?;
    println!(
        "  {} {task_id} is pending again and its files are free",
        "✓".green()
    );
    Ok(())
}

pub fn execute(project_root: &Path) -> anyhow::Result<()> {
    let forge_dir = project_root.join(".forge");

    if !forge_dir.exists() {
        println!(
            "{} Forge is not initialized. Run {} first.",
            "!".yellow(),
            "forge init".cyan()
        );
        return Ok(());
    }

    println!("{}", "FORGE — Sync & Reconcile".bold());
    println!("{}", "=".repeat(40));
    println!();

    // Before anything changes: every file step 4 writes can be written.
    let fresh_tools = crate::detect::detect_tools();
    for tool in fresh_tools.iter().filter(|t| t.available) {
        match tool.agent_type {
            AgentType::Claude => project_file(project_root, "CLAUDE.md").map(drop)?,
            AgentType::Codex => project_file(project_root, "AGENTS.md").map(drop)?,
            AgentType::Gemini => project_file(project_root, "ANTIGRAVITY.md").map(drop)?,
            AgentType::Any => {}
        }
    }

    let task_mgr = TaskManager::new(&forge_dir);
    let state_mgr = StateManager::new(&forge_dir);
    let event_logger = EventLogger::new(&forge_dir);

    // Step 0: What a forge left behind when it ended. A claim through MCP stays, see `give_back`.
    for id in state_mgr.free_of_ended()? {
        println!(
            "  {} {id} was left behind by a forge that ended, pending again",
            "✓".green()
        );
    }
    let tasks = task_mgr.list_tasks()?;

    // Step 1: Reconcile task summary
    println!("  {} Reconciling task summary...", "→".cyan());
    let mut summary = TaskSummary {
        total: tasks.len(),
        ..Default::default()
    };

    let completed_ids: Vec<String> = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Completed)
        .map(|t| t.id.clone())
        .collect();

    for task in &tasks {
        match task.status {
            TaskStatus::Pending => {
                if task.is_blocked(&completed_ids) {
                    summary.blocked += 1;
                } else {
                    summary.pending += 1;
                }
            }
            TaskStatus::Blocked => summary.blocked += 1,
            TaskStatus::Assigned | TaskStatus::InProgress => summary.in_progress += 1,
            TaskStatus::Completed => summary.completed += 1,
            TaskStatus::Failed => summary.failed += 1,
        }
    }

    state_mgr.update_task_summary(summary.clone())?;
    println!(
        "  {} Summary: {} total, {} pending, {} active, {} done, {} blocked",
        "✓".green(),
        summary.total,
        summary.pending,
        summary.in_progress,
        summary.completed,
        summary.blocked
    );

    // Step 2: Release orphaned locks (task Completed or Failed)
    let stale = state_mgr.free_finished()?;
    if stale.is_empty() {
        println!("  {} No stale locks.", "✓".green());
    }
    for id in &stale {
        println!("  {} Released orphaned lock for {}", "✓".green(), id);
    }

    // Step 3: Record the detected tools (picks up newly installed CLIs)
    state_mgr.update_tools(&fresh_tools)?;

    // Step 4: Render adapter configs for each detected tool
    println!("  {} Rendering adapter configs...", "→".cyan());
    let updated_state = state_mgr.load()?;

    let mut apart: Vec<(&'static str, bool)> = Vec::new();
    for tool in &fresh_tools {
        if !tool.available {
            continue;
        }
        let (name, text) = match tool.agent_type {
            AgentType::Claude => ("CLAUDE.md", ClaudeAdapter.context(&updated_state, &tasks)),
            AgentType::Codex => ("AGENTS.md", CodexAdapter.context(&updated_state, &tasks)),
            AgentType::Gemini => (
                "ANTIGRAVITY.md",
                GeminiAdapter.context(&updated_state, &tasks),
            ),
            AgentType::Any => continue,
        };
        let written = context_file::write(project_root, name, &text)?;
        if written.apart {
            println!("    {} {name} is yours and stays as it is", "✓".green());
            apart.push((name, written.included));
        } else {
            println!("    {} {name} updated", "✓".green());
        }
        if let Some(copy) = written.copy {
            println!(
                "    {} Forge's part could hold words of yours. The file as it was before: {copy}",
                "!".yellow()
            );
        }
        // Only a project the user has allowed: agy starts what a trusted folder asks for.
        if tool.agent_type == AgentType::Gemini
            && crate::consent::is_allowed(project_root)
            && let Err(e) = gemini::trust(project_root)
        {
            println!("    {} {e}", "!".yellow());
        }
    }
    say_how_to_include(&apart);

    // Step 5: Log reconciliation event
    event_logger.log(&ForgeEvent::new(
        EventType::StateReconciled,
        format!(
            "State reconciled: {} tasks ({} done, {} pending)",
            summary.total, summary.completed, summary.pending
        ),
    ))?;

    println!();
    println!("{} Sync complete.", "✓".green().bold());

    Ok(())
}

/// Where the tasks for the tools are when a file is the user's own. Once for each file, also when
/// `forge start` syncs after each round.
fn say_how_to_include(apart: &[(&'static str, bool)]) {
    static SAID: Mutex<Vec<&str>> = Mutex::new(Vec::new());
    let new = not_said(apart, &mut SAID.lock().unwrap_or_else(|e| e.into_inner()));
    if new.is_empty() {
        return;
    }
    println!(
        "  {} Forge's list of tasks is in .forge/context/ instead of your {}.",
        "→".cyan(),
        new.join(", ")
    );
    // agy loads no such file by itself, so there is nothing to add.
    for name in new.iter().filter(|name| **name != "ANTIGRAVITY.md") {
        let line = match *name {
            "CLAUDE.md" => "@.forge/context/CLAUDE.md".to_string(),
            _ => format!("Read .forge/context/{name} before you start."),
        };
        println!("    To have your tool read it, add to {name}: {line}");
    }
}

/// The files whose owner has not taken up forge's text and was not told yet.
fn not_said(apart: &[(&'static str, bool)], said: &mut Vec<&'static str>) -> Vec<&'static str> {
    let names = apart.iter().filter(|(_, included)| !included);
    let new: Vec<_> = names
        .map(|(name, _)| *name)
        .filter(|name| !said.contains(name))
        .collect();
    said.extend(&new);
    new
}

#[cfg(test)]
mod tests {
    use super::not_said;

    #[test]
    fn each_file_is_said_once() {
        let mut said = Vec::new();
        let round = [("CLAUDE.md", false), ("AGENTS.md", true)];
        assert_eq!(not_said(&round, &mut said), ["CLAUDE.md"]);
        assert!(not_said(&round, &mut said).is_empty());
        let round = [("CLAUDE.md", false), ("AGENTS.md", false)];
        assert_eq!(not_said(&round, &mut said), ["AGENTS.md"]);
    }
}
