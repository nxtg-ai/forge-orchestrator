use crate::brain::ForgeBrain;
use crate::brain::openai::{DEFAULT_MODEL, OpenAIBrain};
use crate::brain::project_env::openai_key;
use crate::brain::rule_based::RuleBasedBrain;
use crate::core::event::{EventLogger, EventType, ForgeEvent};
use crate::core::governance::GovernanceChecker;
use crate::core::knowledge::{KnowledgeEntry, KnowledgeManager};
use crate::core::plan::PlanManager;
use crate::core::reserve::{Reserved, waits_for};
use crate::core::state::StateManager;
use crate::core::task::{AgentType, CompletedBySource, Task, TaskManager, TaskPhase, TaskStatus};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex};

use super::protocol::{CallToolResult, ToolDefinition};

/// Return all tool definitions for tools/list
pub fn list_tools() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: "forge_get_tasks".into(),
            description: "List all tasks with their current status, assignments, and dependencies"
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "status": {
                        "type": "string",
                        "description": "Filter by status: pending, assigned, in_progress, completed, failed, blocked",
                        "enum": ["pending", "assigned", "in_progress", "completed", "failed", "blocked"]
                    }
                }
            }),
        },
        ToolDefinition {
            name: "forge_claim_task".into(),
            description:
                "Claim a task for an agent — locks associated files and sets status to assigned. The answer \
                 has a claim mark: keep it, and send it as `claim` with forge_complete_task"
                    .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task_id": {
                        "type": "string",
                        "description": "Task ID (e.g., T-001)"
                    },
                    "agent": {
                        "type": "string",
                        "description": "Agent claiming the task: claude, codex, or gemini (gemini runs Antigravity CLI, agy)",
                        "enum": ["claude", "codex", "gemini"]
                    }
                },
                "required": ["task_id", "agent"]
            }),
        },
        ToolDefinition {
            name: "forge_complete_task".into(),
            description: "Mark a task as completed — unlocks files, logs event, updates state. If you \
                          claimed it with forge_claim_task, send the claim mark from that answer as `claim`"
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task_id": {
                        "type": "string",
                        "description": "Task ID (e.g., T-001)"
                    },
                    "result_summary": {
                        "type": "string",
                        "description": "Brief summary of what was accomplished (stored on the task; a repeat completion without one keeps the stored summary)"
                    },
                    "agent": {
                        "type": "string",
                        "description": "Agent completing the task (claude, codex, gemini; gemini runs Antigravity CLI, agy). Defaults to the agent that claimed it; completed_by_source records which"
                    },
                    "claim": {
                        "type": "string",
                        "description": "The claim mark from the answer of forge_claim_task. Without it forge can refuse the report of a task that the user gave back before: it could come from the claim that was taken back"
                    }
                },
                "required": ["task_id"]
            }),
        },
        ToolDefinition {
            name: "forge_get_state".into(),
            description: "Get the full orchestration state — project info, tools, task summary, active locks".into(),
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
        },
        ToolDefinition {
            name: "forge_get_plan".into(),
            description: "Read the master plan (plan.md) — shows task board and details".into(),
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
        },
        ToolDefinition {
            name: "forge_capture_knowledge".into(),
            description: "Capture a piece of knowledge — auto-classifies into research, decision, learning, or pattern".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "title": {
                        "type": "string",
                        "description": "Short title for this knowledge entry"
                    },
                    "content": {
                        "type": "string",
                        "description": "The knowledge content to capture"
                    },
                    "category": {
                        "type": "string",
                        "description": "Optional category override (auto-classified if omitted)",
                        "enum": ["research", "decisions", "learnings", "patterns"]
                    },
                    "source": {
                        "type": "string",
                        "description": "Where this knowledge came from (e.g., 'code review', 'debugging session')"
                    },
                    "task_id": {
                        "type": "string",
                        "description": "Related task ID (e.g., T-001)"
                    },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Tags for easier search"
                    }
                },
                "required": ["title", "content"]
            }),
        },
        ToolDefinition {
            name: "forge_get_knowledge".into(),
            description: "Query the knowledge base — list by category or search by keyword".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "category": {
                        "type": "string",
                        "description": "Filter by category",
                        "enum": ["research", "decisions", "learnings", "patterns"]
                    },
                    "query": {
                        "type": "string",
                        "description": "Search keyword (searches titles, content, and tags)"
                    },
                    "generate_skills": {
                        "type": "boolean",
                        "description": "If true, also generate SKILL.md files from knowledge"
                    }
                }
            }),
        },
        ToolDefinition {
            name: "forge_check_drift".into(),
            description: "Check if work is drifting from the project vision — compares completed tasks against SPEC.md. The free check compares words and names the tasks that do not match (off_spec_tasks); a model gives a score and a text. vision_alignment: 0 = aligned, 1 = drifted, null = not measured (explanation says why)".into(),
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
        },
        ToolDefinition {
            name: "forge_get_health".into(),
            description: "Run a comprehensive governance health check — documentation, architecture, task health, knowledge coverage, and drift detection".into(),
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
        },
        ToolDefinition {
            name: "forge_get_events".into(),
            description: "Query the event log — returns recent events with optional filters".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "count": {
                        "type": "integer",
                        "description": "Number of events to return (default: 50)",
                        "default": 50
                    },
                    "task_id": {
                        "type": "string",
                        "description": "Filter events by task ID (e.g., T-001)"
                    },
                    "event_type": {
                        "type": "string",
                        "description": "Filter by event type",
                        "enum": ["plan_created", "task_created", "task_assigned", "task_started",
                                 "task_completed", "task_failed", "files_locked", "files_unlocked",
                                 "knowledge_captured", "governance_check", "state_reconciled",
                                 "tool_detected", "quality_gate_passed", "quality_gate_failed"]
                    }
                }
            }),
        },
        ToolDefinition {
            name: "forge_set_project".into(),
            description: "Switch the active project — changes which .forge/ directory is used for all subsequent tool calls".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Absolute path to the project root (must contain a .forge/ directory)"
                    }
                },
                "required": ["path"]
            }),
        },
        ToolDefinition {
            name: "forge_create_task".into(),
            description: "Create one pending task from a title and description; returns its task_id for forge_claim_task and forge_complete_task".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "title": {
                        "type": "string",
                        "description": "Short one-line title (max 200 characters)"
                    },
                    "description": {
                        "type": "string",
                        "description": "What the task must achieve"
                    }
                },
                "required": ["title", "description"]
            }),
        },
    ]
}

/// Handle forge_set_project — returns Ok(new_path) or Err(error_result)
pub fn handle_set_project(args: &Value) -> Result<std::path::PathBuf, CallToolResult> {
    let path_str = match args.get("path").and_then(|v| v.as_str()) {
        Some(p) => p,
        None => return Err(CallToolResult::error("Missing required parameter: path")),
    };

    let new_root = std::path::PathBuf::from(path_str);
    if !new_root.join(".forge").exists() {
        return Err(CallToolResult::error(format!(
            "No .forge/ directory found at {path_str}. Run `forge init` in that project first."
        )));
    }

    Ok(new_root)
}

/// Dispatch a tool call to the appropriate handler
pub fn call_tool(name: &str, args: &Value, project_root: &Path) -> CallToolResult {
    if let Err(e) = crate::core::file_name::links_stay_inside(project_root) {
        return CallToolResult::error(e.to_string());
    }

    let forge_dir = project_root.join(".forge");

    if !forge_dir.exists() {
        return CallToolResult::error(
            "Forge is not initialized. Run `forge init` in this project first.",
        );
    }

    tracing::debug!(tool = name, "MCP tool call");
    match name {
        "forge_get_tasks" => handle_get_tasks(args, &forge_dir),
        "forge_create_task" => handle_create_task(args, &forge_dir),
        "forge_claim_task" => handle_claim_task(args, &forge_dir),
        "forge_complete_task" => handle_complete_task(args, &forge_dir),
        "forge_get_state" => handle_get_state(&forge_dir),
        "forge_get_plan" => handle_get_plan(&forge_dir),
        "forge_capture_knowledge" => handle_capture_knowledge(args, &forge_dir),
        "forge_get_knowledge" => handle_get_knowledge(args, &forge_dir),
        "forge_check_drift" => handle_check_drift(project_root),
        "forge_get_health" => handle_get_health(project_root),
        "forge_get_events" => handle_get_events(args, &forge_dir),
        _ => CallToolResult::error(format!("Unknown tool: {name}")),
    }
}

fn handle_get_tasks(args: &Value, forge_dir: &Path) -> CallToolResult {
    let task_mgr = TaskManager::new(forge_dir);

    let tasks = match task_mgr.list_tasks() {
        Ok(t) => t,
        Err(e) => return CallToolResult::error(format!("Failed to list tasks: {e}")),
    };

    // Optional status filter
    let status_filter = args
        .get("status")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let filtered: Vec<_> = if let Some(ref filter) = status_filter {
        tasks
            .into_iter()
            .filter(|t| {
                let status_str = serde_json::to_value(&t.status)
                    .ok()
                    .and_then(|v| v.as_str().map(|s| s.to_string()))
                    .unwrap_or_default();
                status_str == *filter
            })
            .collect()
    } else {
        tasks
    };

    let result = json!({
        "count": filtered.len(),
        "tasks": filtered.iter().map(|t| json!({
            "id": t.id,
            "title": t.title,
            "description": t.description,
            "spec_text": t.elsewhere(),
            "status": t.status,
            "assigned_to": t.assigned_to,
            "depends_on": t.depends_on,
            "locked_files": t.locked_files,
            "acceptance_criteria": t.acceptance_criteria,
            "completed_at": t.completed_at,
            "completed_by": t.completed_by,
            "completed_by_source": t.completed_by_source,
            "result_summary": t.result_summary,
        })).collect::<Vec<_>>()
    });

    CallToolResult::text(serde_json::to_string_pretty(&result).unwrap_or_default())
}

fn handle_create_task(args: &Value, forge_dir: &Path) -> CallToolResult {
    let title = match args.get("title") {
        Some(Value::String(t)) if !t.trim().is_empty() => t.trim(),
        Some(Value::String(_)) => return CallToolResult::error("title must not be empty"),
        Some(_) => return CallToolResult::error("title must be a string"),
        None => return CallToolResult::error("Missing required parameter: title"),
    };
    if title.contains(['\n', '\r']) {
        return CallToolResult::error("title must be a single line");
    }
    if title.chars().count() > 200 {
        return CallToolResult::error("title must be at most 200 characters");
    }
    let description = match args.get("description") {
        Some(Value::String(d)) => d.as_str(),
        Some(_) => return CallToolResult::error("description must be a string"),
        None => return CallToolResult::error("Missing required parameter: description"),
    };

    let task_mgr = TaskManager::new(forge_dir);
    let task = match task_mgr.create_next_task(title, description) {
        Ok(t) => t,
        Err(e) => return CallToolResult::error(format!("Failed to create task: {e}")),
    };

    let event = ForgeEvent::new(
        EventType::TaskCreated,
        format!("Task {} created: {}", task.id, task.title),
    )
    .with_task(&task.id);
    if let Err(e) = EventLogger::new(forge_dir).log(&event) {
        eprintln!("[forge-orchestrator] event log error: {e}");
    }
    // No state.json write here: the summary refreshes on the next claim or completion.

    CallToolResult::text(
        serde_json::to_string_pretty(&json!({
            "task_id": task.id,
            "title": task.title,
            "status": "pending",
            "next": "forge_claim_task, then forge_complete_task",
        }))
        .unwrap_or_default(),
    )
}

/// When this server claimed which task. A claim can be given back and taken by somebody else before
/// this one reports the task as done.
fn our_claims() -> std::sync::MutexGuard<'static, HashMap<String, DateTime<Utc>>> {
    static CLAIMS: LazyLock<Mutex<HashMap<String, DateTime<Utc>>>> =
        LazyLock::new(Default::default);
    CLAIMS.lock().unwrap_or_else(|broken| broken.into_inner())
}

fn our_claim(forge_dir: &Path, task_id: &str) -> String {
    format!("{} {task_id}", forge_dir.display())
}

fn handle_claim_task(args: &Value, forge_dir: &Path) -> CallToolResult {
    let task_id = match args.get("task_id").and_then(|v| v.as_str()) {
        Some(id) => id,
        None => return CallToolResult::error("Missing required parameter: task_id"),
    };

    let agent_str = match args.get("agent").and_then(|v| v.as_str()) {
        Some(a) => a,
        None => return CallToolResult::error("Missing required parameter: agent"),
    };

    let agent: AgentType = match agent_str.parse() {
        Ok(a) => a,
        Err(e) => return CallToolResult::error(format!("Invalid agent: {e}")),
    };

    let task_mgr = TaskManager::new(forge_dir);
    let state_mgr = StateManager::new(forge_dir);
    let event_logger = EventLogger::new(forge_dir);

    // Load task
    let task = match task_mgr.get_task(task_id) {
        Ok(t) => t,
        Err(e) => return CallToolResult::error(format!("Task not found: {e}")),
    };

    // UAT tasks are for human validation only
    if task.phase == Some(TaskPhase::Uat) {
        return CallToolResult::error("UAT tasks are for human validation only");
    }

    // Check if already claimed
    if task.status != TaskStatus::Pending {
        return CallToolResult::error(format!(
            "Task {} is not pending (current status: {:?})",
            task_id, task.status
        ));
    }

    // Check dependencies
    let completed = task_mgr.get_completed_task_ids().unwrap_or_default();
    if task.is_blocked(&completed) {
        return CallToolResult::error(format!(
            "Task {} is blocked by: {}",
            task_id,
            task.depends_on.join(", ")
        ));
    }

    // Check for file conflicts, reserve the files and mark the task, in one step
    let (task, claim) = match state_mgr.claim(task_id, &agent) {
        Ok((Reserved::Yes(task), claim)) => (*task, claim),
        Ok((Reserved::Held(held), _)) => {
            return CallToolResult::error(format!("File conflicts detected: {}", waits_for(&held)));
        }
        Ok((Reserved::NotPending(status), _)) => {
            return CallToolResult::error(format!(
                "Task {task_id} is not pending (current status: {status:?})"
            ));
        }
        Err(e) => return CallToolResult::error(format!("Failed to claim {task_id}: {e}")),
    };
    let mark = claim.map_or_else(String::new, |(lock, mark)| {
        our_claims().insert(our_claim(forge_dir, task_id), lock.locked_at);
        mark
    });

    // Log event
    if let Err(e) = event_logger.log(
        &ForgeEvent::new(
            EventType::TaskAssigned,
            format!("Task {task_id} claimed by {agent}"),
        )
        .with_task(task_id)
        .with_agent(agent.clone()),
    ) {
        eprintln!("[forge-orchestrator] event log error: {e}");
    }

    // Refresh task summary so state.json stays current
    if let Err(e) = state_mgr.refresh_task_summary() {
        eprintln!("[forge-orchestrator] state summary refresh error: {e}");
    }

    CallToolResult::text(
        format!(
            "Task {task_id} claimed by {agent}. Claim mark: {mark}. Keep it, and send it as `claim` when you \
         call forge_complete_task. Files locked: {}",
            if task.locked_files.is_empty() {
                "none. This task names no files, so forge cannot see whether another one works on the same"
                .to_string()
            } else {
                task.locked_files.join(", ")
            }
        ) + &match task.elsewhere() {
            Some(_) => format!(
                "\n\n{}\n\nThe same with its acceptance criteria: {}",
                task.brief(),
                task.file()
            ),
            None => String::new(),
        },
    )
}

fn handle_complete_task(args: &Value, forge_dir: &Path) -> CallToolResult {
    let task_id = match args.get("task_id").and_then(|v| v.as_str()) {
        Some(id) => id,
        None => return CallToolResult::error("Missing required parameter: task_id"),
    };

    let provided_summary = match args.get("result_summary") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(other) => {
            return CallToolResult::error(format!(
                "Invalid result_summary: expected a string, got {other}"
            ));
        }
    };

    // Absent or null means "not given"; any other non-string is refused, not read as absent.
    let explicit_agent: Option<AgentType> = match args.get("agent") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => match s.parse() {
            Ok(AgentType::Any) => {
                return CallToolResult::error(
                    "Invalid agent: 'any' is not a completing agent (use claude, codex or gemini)",
                );
            }
            Ok(a) => Some(a),
            Err(e) => return CallToolResult::error(format!("Invalid agent: {e}")),
        },
        Some(other) => {
            return CallToolResult::error(format!(
                "Invalid agent: expected a string (claude, codex or gemini), got {other}"
            ));
        }
    };

    let mark = match args.get("claim") {
        None | Some(Value::Null) => None,
        // Some agents fill in every field they may leave out.
        Some(Value::String(s)) => Some(s.trim()).filter(|mark| !mark.is_empty()),
        Some(other) => {
            return CallToolResult::error(format!(
                "Invalid claim: expected the mark from forge_claim_task, got {other}"
            ));
        }
    };

    let task_mgr = TaskManager::new(forge_dir);
    let state_mgr = StateManager::new(forge_dir);
    let event_logger = EventLogger::new(forge_dir);

    let named = explicit_agent.clone();
    // Mark completed, keeping the outcome and who completed it on the task itself.
    // A repeat completion overwrites only what it states: a missing summary or agent keeps the
    // stored one, so the outcome never falls back to living only in the event log.
    let complete = |task: &mut Task| {
        let now = chrono::Utc::now();
        let already_completed = task.status == TaskStatus::Completed;
        if let Some(agent) = explicit_agent {
            task.completed_by = Some(agent);
            task.completed_by_source = Some(CompletedBySource::Explicit);
        } else if !(already_completed && task.completed_by.is_some()) {
            // "any" is a scheduling placeholder, not an agent: an unclaimed task completes with no agent.
            task.completed_by = task.assigned_to.clone().filter(|a| *a != AgentType::Any);
            task.completed_by_source = task
                .completed_by
                .as_ref()
                .map(|_| CompletedBySource::Claimer);
        }
        if let Some(summary) = provided_summary {
            task.result_summary = Some(summary.to_string());
        }
        if !already_completed || task.completed_at.is_none() {
            task.completed_at = Some(now);
        }
        task.status = TaskStatus::Completed;
        task.updated_at = now;
    };
    let since = our_claims().get(&our_claim(forge_dir, task_id)).copied();
    let task = match state_mgr.report_done_with(task_id, named.as_ref(), since, mark, complete) {
        Ok(Ok(task)) => task,
        Ok(Err(lock)) => {
            let now = match lock {
                Some(lock) => format!(
                    "{} has it now, by a claim that this report does not name",
                    lock.agent
                ),
                None => "the claim that this report names does not stand any more".to_string(),
            };
            let forgotten = match mark {
                None => {
                    " If the claim is yours, send its mark, from the answer of forge_claim_task, as `claim`."
                }
                Some(_) => "",
            };
            return CallToolResult::error(format!(
                "Task {task_id}: {now}. Nothing was changed.{forgotten} \
                 Otherwise stop here, and tell the user what you did for it. If you are to go on: the user \
                 runs `forge sync --give-back {task_id}`, and you claim it again."
            ));
        }
        Err(e) => return CallToolResult::error(format!("Failed to complete {task_id}: {e}")),
    };
    our_claims().remove(&our_claim(forge_dir, task_id));
    let completed_by = task.completed_by.clone();
    let result_summary = task.result_summary.as_deref().unwrap_or("Task completed");

    // Log event
    let mut event = ForgeEvent::new(
        EventType::TaskCompleted,
        format!("Task {task_id} completed: {result_summary}"),
    )
    .with_task(task_id);
    if let Some(agent) = completed_by {
        event = event.with_agent(agent);
    }
    if let Err(e) = event_logger.log(&event) {
        eprintln!("[forge-orchestrator] event log error: {e}");
    }

    // Refresh task summary so state.json stays current
    if let Err(e) = state_mgr.refresh_task_summary() {
        eprintln!("[forge-orchestrator] state summary refresh error: {e}");
    }

    // Check for newly unblocked tasks
    let completed_ids = task_mgr.get_completed_task_ids().unwrap_or_default();
    let all_tasks = task_mgr.list_tasks().unwrap_or_default();
    let newly_available: Vec<String> = all_tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Pending && !t.is_blocked(&completed_ids))
        .map(|t| format!("{}: {}", t.id, t.title))
        .collect();

    let mut response = format!("Task {task_id} completed.");
    if !newly_available.is_empty() {
        response.push_str(&format!(
            "\n\nNewly available tasks:\n{}",
            newly_available
                .iter()
                .map(|t| format!("  - {t}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }

    CallToolResult::text(response)
}

fn handle_get_state(forge_dir: &Path) -> CallToolResult {
    let state_mgr = StateManager::new(forge_dir);

    match state_mgr.load() {
        Ok(state) => {
            let json = serde_json::to_string_pretty(&state).unwrap_or_default();
            CallToolResult::text(json)
        }
        Err(e) => CallToolResult::error(format!("Failed to load state: {e}")),
    }
}

fn handle_get_plan(forge_dir: &Path) -> CallToolResult {
    let plan_mgr = PlanManager::new(forge_dir);

    if plan_mgr.has_plan() {
        match plan_mgr.read_plan() {
            Ok(content) => CallToolResult::text(content),
            Err(e) => CallToolResult::error(format!("Failed to read plan: {e}")),
        }
    } else {
        CallToolResult::text(
            "No plan exists yet. Use `forge plan --generate` to create one from SPEC.md.",
        )
    }
}

fn handle_capture_knowledge(args: &Value, forge_dir: &Path) -> CallToolResult {
    let title = match args.get("title").and_then(|v| v.as_str()) {
        Some(t) => t,
        None => return CallToolResult::error("Missing required parameter: title"),
    };

    let content = match args.get("content").and_then(|v| v.as_str()) {
        Some(c) => c,
        None => return CallToolResult::error("Missing required parameter: content"),
    };

    // Classify: use explicit category if provided, otherwise auto-classify
    let category = if let Some(cat_str) = args.get("category").and_then(|v| v.as_str()) {
        match cat_str {
            "research" => crate::brain::KnowledgeCategory::Research,
            "decisions" => crate::brain::KnowledgeCategory::Decision,
            "learnings" => crate::brain::KnowledgeCategory::Learning,
            "patterns" => crate::brain::KnowledgeCategory::Pattern,
            _ => crate::brain::KnowledgeCategory::Unknown,
        }
    } else {
        // Auto-classify using the brain
        let brain = RuleBasedBrain;
        brain
            .route_knowledge(content)
            .unwrap_or(crate::brain::KnowledgeCategory::Unknown)
    };

    let knowledge_mgr = KnowledgeManager::new(forge_dir);
    let event_logger = EventLogger::new(forge_dir);

    let mut entry = KnowledgeEntry::new(title, content, &category);

    if let Some(source) = args.get("source").and_then(|v| v.as_str()) {
        entry = entry.with_source(source);
    }
    if let Some(task_id) = args.get("task_id").and_then(|v| v.as_str()) {
        entry = entry.with_task(task_id);
    }
    if let Some(tags) = args.get("tags").and_then(|v| v.as_array()) {
        let tag_strings: Vec<String> = tags
            .iter()
            .filter_map(|t| t.as_str().map(String::from))
            .collect();
        entry = entry.with_tags(tag_strings);
    }

    let entry_id = entry.id.clone();
    let cat_name = entry.category.clone();

    if let Err(e) = knowledge_mgr.capture(&entry) {
        return CallToolResult::error(format!("Failed to capture knowledge: {e}"));
    }

    // Log event
    if let Err(e) = event_logger.log(&ForgeEvent::new(
        EventType::KnowledgeCaptured,
        format!("Knowledge captured: {title} (category: {cat_name})"),
    )) {
        eprintln!("[forge-orchestrator] event log error: {e}");
    }

    CallToolResult::text(format!(
        "Knowledge captured:\n  ID: {entry_id}\n  Category: {cat_name}\n  Title: {title}"
    ))
}

fn handle_get_knowledge(args: &Value, forge_dir: &Path) -> CallToolResult {
    let knowledge_mgr = KnowledgeManager::new(forge_dir);

    // Search mode
    if let Some(query) = args.get("query").and_then(|v| v.as_str()) {
        let results = match knowledge_mgr.search(query) {
            Ok(r) => r,
            Err(e) => return CallToolResult::error(format!("Search failed: {e}")),
        };

        let output = json!({
            "query": query,
            "count": results.len(),
            "entries": results.iter().map(|e| json!({
                "id": e.id,
                "category": e.category,
                "title": e.title,
                "content": e.content,
                "tags": e.tags,
                "created_at": e.created_at.to_rfc3339(),
            })).collect::<Vec<_>>()
        });

        return CallToolResult::text(serde_json::to_string_pretty(&output).unwrap_or_default());
    }

    // Category filter mode. Some clients send an optional field as "".
    let category = args
        .get("category")
        .and_then(|v| v.as_str())
        .filter(|c| !c.is_empty());
    let entries = match knowledge_mgr.list(category) {
        Ok(e) => e,
        Err(e) => return CallToolResult::error(format!("Failed to list knowledge: {e}")),
    };

    // Optionally generate SKILL.md files
    if args
        .get("generate_skills")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        match knowledge_mgr.generate_all_skills() {
            Ok(generated) => {
                if !generated.is_empty() {
                    eprintln!(
                        "[forge-mcp] Generated SKILL.md files: {}",
                        generated.join(", ")
                    );
                }
            }
            Err(e) => eprintln!("[forge-mcp] Failed to generate skills: {e}"),
        }
    }

    let output = json!({
        "category": category.unwrap_or("all"),
        "count": entries.len(),
        "entries": entries.iter().map(|e| json!({
            "id": e.id,
            "category": e.category,
            "title": e.title,
            "content": e.content,
            "tags": e.tags,
            "source": e.source,
            "task_id": e.task_id,
            "created_at": e.created_at.to_rfc3339(),
        })).collect::<Vec<_>>()
    });

    CallToolResult::text(serde_json::to_string_pretty(&output).unwrap_or_default())
}

/// Create the configured brain from state.json
fn get_configured_brain(project_root: &Path) -> Box<dyn crate::brain::ForgeBrain> {
    let state_mgr = StateManager::new(project_root.join(".forge"));
    if let Ok(state) = state_mgr.load() {
        match state.brain.provider.as_str() {
            "openai" => {
                let model = state.brain.model.as_deref().unwrap_or(DEFAULT_MODEL);
                Box::new(OpenAIBrain::new(model, openai_key(project_root)))
            }
            _ => Box::new(RuleBasedBrain),
        }
    } else {
        Box::new(RuleBasedBrain)
    }
}

fn handle_check_drift(project_root: &Path) -> CallToolResult {
    let checker = GovernanceChecker::new(project_root);
    let brain = get_configured_brain(project_root);

    let report = checker.full_check(brain.as_ref());

    let drift_json = match &report.drift {
        Some(drift) => json!({
            "vision_alignment": drift.vision_alignment,
            "explanation": drift.explanation,
            "off_spec_tasks": drift.off_spec,
            "judged_tasks": drift.judged_tasks,
            "completed_tasks": drift.completed_tasks,
            "total_tasks": drift.total_tasks,
        }),
        None => json!({
            "vision_alignment": null,
            "explanation": "Not measured: no SPEC.md in the project to compare the tasks with.",
        }),
    };

    // Log governance event
    let forge_dir = project_root.join(".forge");
    let event_logger = EventLogger::new(&forge_dir);
    if let Err(e) = event_logger.log(&ForgeEvent::new(
        EventType::GovernanceCheck,
        format!("Drift check: {}", report.summary),
    )) {
        eprintln!("[forge-orchestrator] event log error: {e}");
    }

    let output = json!({
        "drift": drift_json,
        "summary": report.summary,
    });

    CallToolResult::text(serde_json::to_string_pretty(&output).unwrap_or_default())
}

fn handle_get_health(project_root: &Path) -> CallToolResult {
    let checker = GovernanceChecker::new(project_root);
    let brain = get_configured_brain(project_root);

    let report = checker.full_check(brain.as_ref());

    // Log governance event
    let forge_dir = project_root.join(".forge");
    let event_logger = EventLogger::new(&forge_dir);
    if let Err(e) = event_logger.log(&ForgeEvent::new(
        EventType::GovernanceCheck,
        format!("Health check: {}", report.summary),
    )) {
        eprintln!("[forge-orchestrator] event log error: {e}");
    }

    let output = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "stage": env!("FORGE_STAGE"),
        "health_score": report.health_score,
        "summary": report.summary,
        "findings": report.findings.iter().map(|f| json!({
            "category": f.category,
            "severity": f.severity,
            "message": f.message,
            "suggestion": f.suggestion,
        })).collect::<Vec<_>>(),
        "drift": report.drift.map(|d| json!({
            "vision_alignment": d.vision_alignment,
            "explanation": d.explanation,
            "off_spec_tasks": d.off_spec,
            "judged_tasks": d.judged_tasks,
            "completed_tasks": d.completed_tasks,
            "total_tasks": d.total_tasks,
        })),
    });

    CallToolResult::text(serde_json::to_string_pretty(&output).unwrap_or_default())
}

fn handle_get_events(args: &Value, forge_dir: &Path) -> CallToolResult {
    let event_logger = EventLogger::new(forge_dir);

    let count = args.get("count").and_then(|v| v.as_u64()).unwrap_or(50) as usize;

    let task_filter = args.get("task_id").and_then(|v| v.as_str());
    let type_filter = args.get("event_type").and_then(|v| v.as_str());

    let events = match event_logger.read_recent(count.max(500)) {
        Ok(e) => e,
        Err(e) => return CallToolResult::error(format!("Failed to read events: {e}")),
    };

    let filtered: Vec<_> = events
        .into_iter()
        .filter(|e| {
            if let Some(tid) = task_filter
                && e.task_id.as_deref() != Some(tid)
            {
                return false;
            }
            if let Some(et) = type_filter {
                let type_str = serde_json::to_string(&e.event_type).unwrap_or_default();
                let type_str = type_str.trim_matches('"');
                if type_str != et {
                    return false;
                }
            }
            true
        })
        .collect();

    // Take only the last `count` after filtering
    let start = filtered.len().saturating_sub(count);
    let result: Vec<_> = filtered[start..]
        .iter()
        .map(|e| {
            json!({
                "timestamp": e.timestamp.to_rfc3339(),
                "event_type": e.event_type,
                "task_id": e.task_id,
                "agent": e.agent,
                "message": e.message,
                "duration_ms": e.duration_ms,
                "exit_code": e.exit_code,
            })
        })
        .collect();

    CallToolResult::text(serde_json::to_string_pretty(&result).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_list_tools_returns_twelve() {
        let tools = list_tools();
        assert_eq!(tools.len(), 12);
        assert_eq!(tools[0].name, "forge_get_tasks");
        assert_eq!(tools[1].name, "forge_claim_task");
        assert_eq!(tools[2].name, "forge_complete_task");
        assert_eq!(tools[3].name, "forge_get_state");
        assert_eq!(tools[4].name, "forge_get_plan");
        assert_eq!(tools[5].name, "forge_capture_knowledge");
        assert_eq!(tools[6].name, "forge_get_knowledge");
        assert_eq!(tools[7].name, "forge_check_drift");
        assert_eq!(tools[8].name, "forge_get_health");
        assert_eq!(tools[9].name, "forge_get_events");
        assert_eq!(tools[10].name, "forge_set_project");
        // New tools are appended, so existing positions never move.
        assert_eq!(tools[11].name, "forge_create_task");
    }

    #[test]
    fn test_call_unknown_tool() {
        let result = call_tool("nonexistent", &json!({}), Path::new("/tmp/fake"));
        assert!(result.is_error.unwrap_or(false));
    }

    #[test]
    fn test_call_tool_without_forge_init() {
        let result = call_tool(
            "forge_get_tasks",
            &json!({}),
            Path::new("/tmp/no-forge-here"),
        );
        assert!(result.is_error.unwrap_or(false));
        assert!(result.content[0].text.contains("not initialized"));
    }

    #[test]
    fn test_get_health_reports_version_and_stage() {
        let dir = tempfile::tempdir().unwrap();
        let result = handle_get_health(dir.path());
        let output: Value = serde_json::from_str(&result.content[0].text).unwrap();
        assert_eq!(output["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(output["stage"], env!("FORGE_STAGE"));
        // The label is derived from the two STAGE axes (see build.rs), never stored.
        let stage_file = include_str!("../../STAGE");
        let field = |key: &str| {
            stage_file
                .lines()
                .find_map(|l| l.trim().strip_prefix(key)?.strip_prefix(':'))
                .map(str::trim)
                .unwrap()
        };
        let expected = match (field("distribution"), field("maturity")) {
            ("internal", _) => "internal",
            (_, "pre-alpha" | "dogfood") => "public preview",
            (_, "rc") => "release candidate",
            (_, m) => m,
        };
        assert_eq!(output["stage"], expected);
    }

    #[test]
    fn a_server_knows_when_its_claim_went_to_somebody_else() {
        let dir = tempfile::tempdir().unwrap();
        let forge_dir = dir.path().join(".forge");
        let state = StateManager::new(&forge_dir);
        state.save(&Default::default()).unwrap();
        let tasks = TaskManager::new(&forge_dir);
        tasks.create_task(&Task::new("T-001", "Work", "")).unwrap();
        let text = |result: CallToolResult| result.content[0].text.clone();
        let claim = json!({"task_id": "T-001", "agent": "claude"});
        // The report names nobody.
        let done = json!({"task_id": "T-001"});

        assert!(text(handle_claim_task(&claim, &forge_dir)).contains("claimed by claude"));
        state.give_back("T-001").unwrap();
        // The same kind of agent, through another server.
        let again = state.reserve("T-001", &AgentType::Claude, None, false);
        assert!(matches!(again, Ok(Reserved::Yes(_))));
        let late = text(handle_complete_task(&done, &forge_dir));
        assert!(late.contains("claude has it now"), "{late}");
        let status = || tasks.get_task("T-001").unwrap().status;
        assert_eq!(status(), TaskStatus::Assigned);

        state.give_back("T-001").unwrap();
        handle_claim_task(&claim, &forge_dir);
        handle_complete_task(&done, &forge_dir);
        assert_eq!(status(), TaskStatus::Completed);
    }
}
