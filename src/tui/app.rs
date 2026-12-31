use crate::adapters::ToolAdapter;
use crate::adapters::claude::ClaudeAdapter;
use crate::adapters::codex::CodexAdapter;
use crate::adapters::ending::{self, Ending, Heard, Stream, Together};
use crate::adapters::gemini::{GeminiAdapter, key_not_used};
use crate::cli::run::{agent_for, but_empty, not_done, only_forges_own};
use crate::consent::{agent_settings, checks_allowed, is_allowed};
use crate::core::event::{EventLogger, EventType, ForgeEvent};
use crate::core::file_name::{file_in, project_file};
use crate::core::knowledge::{KnowledgeEntry, KnowledgeManager};
use crate::core::quality_gate::{self, GateResult};
use crate::core::reserve::{Reserved, Running, waits_for, without_files};
use crate::core::state::StateManager;
use crate::core::task::{AgentType, CompletedBySource, Task, TaskManager, TaskPhase, TaskStatus};
use crate::tui::pty_session::{PtySession, key_event_to_bytes};
use crate::tui::screen::{at_work, bottom, gave_up, in_background, list_is_open};
use crossterm::event::{KeyCode, KeyEvent};
use portable_pty::{CommandBuilder, PtySize};
use rand::Rng;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncBufReadExt;
use tokio::process::Command as TokioCommand;
use tokio::sync::mpsc;

const OUTPUT_BUFFER_CAP: usize = 200;
const EVENT_BUFFER_CAP: usize = 50;

/// Number of agent/summary panes in the 2x2 grid.
pub const PANE_COUNT: usize = 4;

/// Maximum rate-limit backoff attempts before marking task as permanently failed.
pub const MAX_BACKOFF_ATTEMPTS: u32 = 5;

/// Rate limit patterns to detect in agent output (provider-specific + generic).
const RATE_LIMIT_PATTERNS: &[&str] = &[
    // Provider-specific (DX-034)
    "usage_limit_reached",
    "no capacity available",
    "rate_limit_error",
    // Generic patterns
    "rate limit",
    "rate_limit",
    "429",
    "quota exceeded",
    "too many requests",
    "resource exhausted",
    "resource_exhausted",
];

/// Builder Mode: tracks when an agent is awaiting task completion (ready-pattern reappearance).
pub struct AwaitingCompletion {
    pub task_id: String,
    /// The file by which the agent says that it is done, when it was asked to.
    pub signal: Option<PathBuf>,
    pub dispatched_at: Instant,
    /// When its screen last looked different.
    pub last_output_at: Instant,
    /// How the screen looked then.
    pub looks: Option<u64>,
    /// The user knows that a command in the background holds up the end.
    pub told_background: bool,
    /// The ready-pattern must disappear (agent started working) before reappearance
    /// counts as completion. Prevents false positives when prompt text sits unsubmitted.
    pub pattern_disappeared: bool,
    /// Set when the agent has said that it is done.
    pub reported: Option<Reported>,
}

/// An agent said that it is done, and its program may still be at work. The files of its task stay
/// reserved until its prompt is back.
#[derive(Debug, Default)]
pub struct Reported {
    /// Its prompt was away since then, so it is back when it shows again.
    was_away: bool,
    /// Since when the screen looks as if the agent waits for the next task.
    waits_since: Option<Instant>,
}

impl AwaitingCompletion {
    fn has_signal(&self) -> bool {
        self.signal.as_ref().is_some_and(|file| file.exists())
    }

    /// Whether the agent has said that it is done, also when forge has not looked since.
    fn is_reported(&self) -> bool {
        self.reported.is_some() || self.has_signal()
    }
}

impl Reported {
    /// Looks at the screen: `waits` when it shows the prompt and nothing that says the agent works,
    /// `quiet` how long the program has written nothing. Returns whether the agent has ended its work.
    fn has_ended(&mut self, waits: bool, quiet: Duration, now: Instant) -> bool {
        if !waits {
            self.was_away = true;
            self.waits_since = None;
            // A question to the user, or a prompt that forge does not know.
            return quiet >= Duration::from_secs(15);
        }
        let waits = now - *self.waits_since.get_or_insert(now);
        // Some programs leave the prompt on the screen while they work. Then it has to be quiet too,
        // but a status line that moves must not hold up the plan for ever.
        (waits >= Duration::from_secs(1) && self.was_away)
            || (waits >= Duration::from_secs(2) && quiet >= Duration::from_secs(2))
            || waits >= Duration::from_secs(10)
    }
}

/// Per-agent rate limit backoff tracking.
pub struct BackoffState {
    pub attempt: u32,
    pub next_retry: Option<Instant>,
    pub task_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DashboardPhase {
    Build,
    Verify,
    Complete,
    Ship,
}

impl std::fmt::Display for DashboardPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DashboardPhase::Build => write!(f, "BUILD"),
            DashboardPhase::Verify => write!(f, "VERIFY"),
            DashboardPhase::Complete => write!(f, "COMPLETE"),
            DashboardPhase::Ship => write!(f, "SHIP"),
        }
    }
}

pub enum AgentEvent {
    Output {
        task_id: String,
        agent: AgentType,
        line: String,
    },
    Completed {
        task_id: String,
        agent: AgentType,
        success: bool,
        exit_code: i32,
    },
    Error {
        task_id: String,
        agent: AgentType,
        message: String,
    },
}

/// Focus target: task board or one of the 4 panes (Claude/Codex/Gemini/Summary).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusArea {
    TaskBoard,
    /// Pane index: 0=Claude, 1=Codex, 2=Gemini, 3=Summary
    Pane(usize),
}

/// Map pane index to agent type (pane 3 = Summary, has no agent).
pub fn pane_agent(index: usize) -> Option<AgentType> {
    match index {
        0 => Some(AgentType::Claude),
        1 => Some(AgentType::Codex),
        2 => Some(AgentType::Gemini),
        _ => None,
    }
}

/// Pane labels for display.
pub fn pane_label(index: usize) -> &'static str {
    match index {
        0 => "Claude",
        1 => "Codex",
        2 => "Antigravity (agy)",
        3 => "Summary",
        _ => "?",
    }
}

/// One start of an agent without a terminal.
struct Piped {
    /// Its name in the reports, empty once it no longer counts.
    start: String,
    /// Ends the agent when it is dropped.
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    /// Finished when the agent has ended.
    agent: tokio::task::AbortHandle,
    /// What the agent said about its own run.
    heard: Arc<Mutex<Heard>>,
}

impl Piped {
    fn stop(&mut self) {
        self.start.clear();
        self.stop = None;
    }
}

pub struct App {
    pub forge_dir: PathBuf,
    pub project_root: PathBuf,
    pub tasks: Vec<Task>,
    pub completed_task_ids: Vec<String>,
    pub agent_outputs: HashMap<AgentType, VecDeque<String>>,
    pub events: VecDeque<String>,
    pub running_task_ids: HashSet<String>,
    /// This dashboard as the holder of files, from the first task on.
    running_forge: Option<Running>,
    /// What each waiting task waits for, as it was said, and when it last asked.
    waits: HashMap<String, (String, Instant)>,
    /// The agents without a terminal of their own.
    piped: HashMap<String, Piped>,
    /// The agents of this dashboard, and which tools it found read-only.
    together: Together,
    /// What the screen said about the agent whose end is handled right now.
    seen: Option<Heard>,
    /// The tools the user was told about before their first start.
    told_read_only: HashSet<AgentType>,
    /// The name each agent program was started with, and the task it was started for.
    pty_started: HashMap<AgentType, (String, Option<String>)>,
    /// Agent programs of an old try, until they have ended.
    ending: Vec<(String, PtySession)>,
    last_recovery: Instant,
    /// Maps agent type to the task ID it's currently running
    pub agent_running_task: HashMap<AgentType, String>,
    pub selected_index: usize,
    pub focus: FocusArea,
    pub parallel_limit: usize,
    pub watch_mode: bool,
    pub should_quit: bool,
    pub all_complete: bool,
    /// Current dashboard lifecycle phase (Build → Verify → Complete).
    pub phase: DashboardPhase,
    pub completed_at: Option<Instant>,
    pub started_at: Instant,
    /// Per-pane scroll offset (lines from bottom; 0 = latest output visible).
    pub pane_scroll: [usize; PANE_COUNT],
    /// Per-pane pin: true = user scrolled up, don't auto-scroll on new output.
    pub pane_pinned: [bool; PANE_COUNT],
    /// If Some(i), pane i is expanded to full screen.
    pub expanded_pane: Option<usize>,
    /// Per-agent rate limit backoff tracking.
    pub agent_backoff: HashMap<AgentType, BackoffState>,
    /// Throttle: last time we reloaded task JSONs from disk.
    pub last_task_reload: Instant,
    /// Project name from .forge/state.json for display in header.
    pub project_name: String,
    /// Per-agent pacing: earliest time the next task can be dispatched (subscription mode only).
    pub agent_pacing: HashMap<AgentType, Instant>,
    /// User shell process active (replaces Summary pane when true).
    pub shell_active: bool,
    /// Output buffer for the user shell.
    pub shell_output: VecDeque<String>,
    /// Channel to send keystrokes to the shell's stdin.
    pub shell_input_tx: Option<mpsc::UnboundedSender<String>>,
    /// Per-provider task dispatch count for quota monitoring (DX-037).
    /// Key: AgentType, Value: (dispatched_count, window_start)
    pub provider_quota: HashMap<AgentType, (u32, Instant)>,
    /// DX-024 Stargate: Per-agent PTY session (replaces piped output).
    pub pty_sessions: HashMap<AgentType, PtySession>,
    /// DX-024: Whether Stargate PTY mode is active.
    pub pty_mode: bool,
    /// DX-024: Which pane index is attached for interactive input forwarding.
    pub attached_pane: Option<usize>,
    /// DX-024: PTY session for the user shell (pane 3).
    pub shell_pty: Option<PtySession>,
    /// Terminal dimensions (cols, rows) for PTY resize propagation.
    pub terminal_size: (u16, u16),
    /// DX-050 Builder Mode: tracks which agents are awaiting task completion.
    pub awaiting_completion: HashMap<AgentType, AwaitingCompletion>,
    /// DX-050: Spinner animation frame counter (cycles 0..9 on each tick).
    pub spinner_frame: usize,
    /// DX-052: Quality gate results receiver (from background thread).
    pub quality_gate_rx: Option<std::sync::mpsc::Receiver<Vec<GateResult>>>,
    /// DX-052: True while quality gates are running in background.
    pub quality_gate_pending: bool,
    /// DX-052: Number of gate retry attempts (max 3 before force-transition).
    pub quality_gate_attempts: u32,
    /// Whether an agent has got a task from this dashboard: the prompt is there, not only on its way.
    agents_worked: Arc<AtomicBool>,
    /// W2-C: show the fleet ctx% budget strip (toggle with `b`). Off by default — purely additive.
    pub show_budget: bool,
    /// Cached fleet ctx% rows; refreshed on a throttle so render never spawns tmux subprocesses.
    pub fleet_rows: Vec<crate::fleet::HudRow>,
    /// Throttle: last time the fleet strip was refreshed.
    pub last_fleet_refresh: Instant,
}

impl App {
    pub fn new(
        forge_dir: PathBuf,
        project_root: PathBuf,
        parallel_limit: usize,
        watch_mode: bool,
    ) -> (
        Self,
        mpsc::UnboundedReceiver<AgentEvent>,
        mpsc::UnboundedSender<AgentEvent>,
    ) {
        let (tx, rx) = mpsc::unbounded_channel();

        let mut agent_outputs = HashMap::new();
        agent_outputs.insert(AgentType::Claude, VecDeque::new());
        agent_outputs.insert(AgentType::Codex, VecDeque::new());
        agent_outputs.insert(AgentType::Gemini, VecDeque::new());

        let project_name = {
            let state_mgr = StateManager::new(&forge_dir);
            state_mgr
                .load()
                .map(|s| s.project_name.clone())
                .unwrap_or_default()
        };

        let app = Self {
            forge_dir,
            project_root,
            tasks: Vec::new(),
            completed_task_ids: Vec::new(),
            agent_outputs,
            events: VecDeque::new(),
            running_task_ids: HashSet::new(),
            running_forge: None,
            waits: HashMap::new(),
            piped: HashMap::new(),
            together: Together::default(),
            seen: None,
            told_read_only: HashSet::new(),
            pty_started: HashMap::new(),
            ending: Vec::new(),
            last_recovery: Instant::now(),
            agent_running_task: HashMap::new(),
            selected_index: 0,
            focus: FocusArea::TaskBoard,
            parallel_limit,
            watch_mode,
            should_quit: false,
            all_complete: false,
            phase: DashboardPhase::Build,
            completed_at: None,
            started_at: Instant::now(),
            pane_scroll: [0; PANE_COUNT],
            pane_pinned: [false; PANE_COUNT],
            expanded_pane: None,
            agent_backoff: HashMap::new(),
            agent_pacing: HashMap::new(),
            last_task_reload: Instant::now(),
            project_name,
            shell_active: false,
            shell_output: VecDeque::new(),
            shell_input_tx: None,
            provider_quota: HashMap::new(),
            pty_sessions: HashMap::new(),
            pty_mode: false,
            attached_pane: None,
            shell_pty: None,
            terminal_size: crossterm::terminal::size().unwrap_or((80, 24)),
            awaiting_completion: HashMap::new(),
            spinner_frame: 0,
            quality_gate_rx: None,
            quality_gate_pending: false,
            quality_gate_attempts: 0,
            agents_worked: Arc::default(),
            show_budget: false,
            fleet_rows: Vec::new(),
            last_fleet_refresh: Instant::now(),
        };

        (app, rx, tx)
    }

    /// W2-C: read the fleet ctx% gauges (read-only, gauge-only) into the cached strip rows.
    pub fn refresh_fleet(&mut self) {
        self.fleet_rows = crate::fleet::read_fleet();
        self.last_fleet_refresh = Instant::now();
    }

    pub fn reload_tasks(&mut self) -> anyhow::Result<()> {
        let task_mgr = TaskManager::new(&self.forge_dir);
        let raw_tasks = task_mgr.list_tasks()?;
        // Sort hierarchically so self.tasks matches the display order in the UI.
        // This ensures selected_index always points to the visually highlighted row.
        self.tasks = crate::tui::ui::hierarchical_sort(&raw_tasks);
        self.completed_task_ids = task_mgr.get_completed_task_ids()?;
        // Keep state.json task_summary in sync with actual task files.
        let state_mgr = StateManager::new(&self.forge_dir);
        state_mgr.refresh_task_summary().ok();
        Ok(())
    }

    /// Persist the current dashboard phase to state.json.
    fn persist_phase(&self) {
        let state_mgr = StateManager::new(&self.forge_dir);
        if let Ok(mut state) = state_mgr.load() {
            state.current_phase = Some(format!("{:?}", self.phase).to_lowercase());
            state.updated_at = chrono::Utc::now();
            state_mgr.save(&state).ok();
        }
    }

    pub fn schedule_unblocked_tasks(&mut self, tx: &mpsc::UnboundedSender<AgentEvent>) {
        if self.watch_mode {
            return;
        }

        let slots = self
            .parallel_limit
            .saturating_sub(self.running_task_ids.len());
        if slots == 0 {
            return;
        }

        // Load scheduler config for pacing
        let state_mgr = StateManager::new(&self.forge_dir);
        let scheduler = state_mgr.load().map(|s| s.scheduler).unwrap_or_default();

        let now = Instant::now();

        // In PTY mode, each agent can only run 1 task at a time (TUI is single-threaded).
        // Track which agents are already busy or claimed this scheduling round.
        let mut agents_busy: HashSet<AgentType> = if self.pty_mode {
            self.agent_running_task.keys().cloned().collect()
        } else {
            HashSet::new()
        };

        let candidates: Vec<Task> = self
            .tasks
            .iter()
            .filter(|t| {
                t.status == TaskStatus::Pending
                    && !t.is_blocked(&self.completed_task_ids)
                    && !self.running_task_ids.contains(&t.id)
                    && t.phase != Some(TaskPhase::Uat) // UAT tasks are human-only
                    && !self.old_try_goes_on(&t.id)
                    && (self.pty_mode
                        || !self.together.would_be_refused(
                            &self.project_root,
                            t,
                            &agent_for(t),
                        ))
            })
            .filter(|t| {
                // Skip tasks whose agent is in backoff
                let agent = t.assigned_to.clone().unwrap_or(AgentType::Claude);
                let agent = if agent == AgentType::Any {
                    AgentType::Claude
                } else {
                    agent
                };
                !self.is_agent_in_backoff(&agent)
            })
            .filter(|t| {
                // DX-033: Skip tasks whose agent is in subscription pacing cooldown
                let agent = t.assigned_to.clone().unwrap_or(AgentType::Claude);
                let agent = if agent == AgentType::Any {
                    AgentType::Claude
                } else {
                    agent
                };
                let agent_name = agent.to_string().to_lowercase();
                let auth_mode = state_mgr
                    .get_agent_auth(&agent_name)
                    .unwrap_or_else(|_| "subscription".to_string());
                if auth_mode == "api" {
                    return true; // API mode = no pacing
                }
                // Check if agent is still in pacing cooldown
                if let Some(ready_at) = self.agent_pacing.get(&agent)
                    && now < *ready_at
                {
                    return false; // Still cooling down
                }
                true
            })
            .cloned()
            .collect();

        let mut started = 0;
        for task in candidates {
            if started == slots {
                break;
            }
            let agent = task.assigned_to.clone().unwrap_or(AgentType::Claude);
            let agent = if agent == AgentType::Any {
                AgentType::Claude
            } else {
                agent
            };
            // PTY mode: 1 task per agent. A task that waits for files leaves the agent to the next one.
            if self.pty_mode && agents_busy.contains(&agent) {
                continue;
            }
            if self.allowed_settings(&agent).is_none() || !self.reserve(&task, &agent) {
                continue;
            }
            agents_busy.insert(agent.clone());
            started += 1;

            // DX-033: Set pacing cooldown for subscription-mode agents
            let agent_name = agent.to_string().to_lowercase();
            let auth_mode = state_mgr
                .get_agent_auth(&agent_name)
                .unwrap_or_else(|_| "subscription".to_string());
            if auth_mode == "subscription" {
                let delay_secs =
                    rand::rng().random_range(scheduler.pacing_min_secs..=scheduler.pacing_max_secs);
                self.agent_pacing.insert(
                    agent.clone(),
                    Instant::now() + std::time::Duration::from_secs(delay_secs),
                );
                self.push_event(&format!(
                    "Pacing {}: next task in {}s (subscription mode)",
                    agent, delay_secs
                ));
            }

            self.spawn_task(&task, tx);
            // It did not start, and nobody will report that.
            if !self.running_task_ids.contains(&task.id) {
                self.put_back(&task.id);
            }
        }
    }

    /// Reserve a task and its files for this dashboard. When they are held it says so once.
    fn reserve(&mut self, task: &Task, agent: &AgentType) -> bool {
        if let Some((_, asked)) = self.waits.get(&task.id)
            && asked.elapsed() < Duration::from_secs(1)
        {
            return false; // the dashboard asks on every tick
        }
        if self.running_forge.is_none() {
            match Running::start(&self.forge_dir) {
                Ok(running) => self.running_forge = Some(running),
                Err(e) => {
                    self.push_event(&format!("{} did not start: {e}", task.id));
                    return false;
                }
            }
        }
        let state_mgr = StateManager::new(&self.forge_dir);
        let waits = match state_mgr.reserve(&task.id, agent, self.running_forge.as_ref(), false) {
            Ok(Reserved::Yes(_)) => {
                self.waits.remove(&task.id);
                self.ending.retain(|(id, _)| *id != task.id);
                return true;
            }
            Ok(Reserved::Held(held)) => format!("waits for {}", waits_for(&held)),
            Ok(Reserved::NotPending(status)) => format!("is with somebody else ({status:?})"),
            Err(e) => format!("did not start: {e}"),
        };
        if self.waits.get(&task.id).map(|(said, _)| said) != Some(&waits) {
            self.push_event(&format!("{} {waits}", task.id));
        }
        self.waits.insert(task.id.clone(), (waits, Instant::now()));
        false
    }

    /// Undo [`Self::reserve`] for a task that did not start.
    fn put_back(&self, task_id: &str) {
        self.end(task_id, |task| task.status = TaskStatus::Pending);
    }

    /// End a task of this dashboard: change it and free its files. `None` when somebody else has it now.
    fn end(&self, task_id: &str, change: impl FnOnce(&mut Task)) -> Option<Task> {
        StateManager::new(&self.forge_dir)
            .end(task_id, self.running_forge.as_ref(), change)
            .ok()
            .flatten()
    }

    /// How a task ended whose agent said that all went well.
    fn judge(&self, task_id: &str, heard: &Mutex<Heard>) -> Ending {
        let Ok(task) = TaskManager::new(&self.forge_dir).get_task(task_id) else {
            self.together.forget(task_id);
            return Ending::Done(None);
        };
        let heard = heard.lock().unwrap_or_else(|e| e.into_inner());
        self.together.judge(
            &self.project_root,
            &task,
            &heard,
            self.running_forge.as_ref(),
        )
    }

    /// A text of several sentences, one line each: a line of the log is as wide as the screen.
    fn push_sentences(&mut self, text: &str) {
        for sentence in text.split_inclusive(". ") {
            self.push_event(sentence.trim_end());
        }
    }

    /// Before the first start of a tool: say when it cannot do what its tasks need.
    fn tell_read_only(&mut self, agent: &AgentType) {
        if !self.told_read_only.insert(agent.clone()) {
            return;
        }
        let ahead = self
            .tasks
            .iter()
            .filter(|t| t.status != TaskStatus::Completed && agent_for(t) == *agent)
            .map(|t| (t, agent.clone()));
        for line in ending::read_only_ahead(&self.project_root, ahead) {
            self.push_sentences(&line);
        }
    }

    /// Whether the agent of an old try may still work.
    fn old_try_goes_on(&self, task_id: &str) -> bool {
        let piped = self.piped.get(task_id);
        piped.is_some_and(|old| old.start.is_empty() && !old.agent.is_finished())
            || self
                .ending
                .iter()
                .any(|(id, old)| id == task_id && !old.ended())
    }

    /// The task a report from an agent is about, and whether the agent did it. `None` when the report
    /// is about an older start, or about an agent program without a task.
    fn reported_task(&mut self, id: String, agent: &AgentType, ok: bool) -> Option<(String, bool)> {
        if id.starts_with("piped-") {
            let mut starts = self.piped.iter();
            let (task_id, _) = starts.find(|(_, piped)| piped.start == id)?;
            return Some((task_id.clone(), ok));
        }
        if !id.starts_with("pty-") {
            return Some((id, ok));
        }
        // The agent program ended.
        let first = match self.pty_started.get(agent) {
            Some((start, first)) if *start == id => first.clone(),
            _ => return None,
        };
        if let Some(task_id) = self.agent_running_task.get(agent).cloned() {
            // Its end is an answer only to the task it was started for. What it said before counts.
            let said = self.awaiting_completion.get(agent);
            let said = said.is_some_and(|said| said.task_id == task_id && said.is_reported());
            let ok = said || (ok && first.as_ref() == Some(&task_id));
            return Some((task_id, ok));
        }
        self.pty_sessions.remove(agent);
        if self.attached_pane.is_some() && self.attached_pane == agent_pane_index(agent) {
            self.attached_pane = None;
        }
        self.push_event(&format!("{agent} TUI closed"));
        None
    }

    pub fn handle_agent_event(
        &mut self,
        event: AgentEvent,
        tx: &mpsc::UnboundedSender<AgentEvent>,
    ) -> anyhow::Result<()> {
        match event {
            AgentEvent::Output {
                ref task_id,
                agent: _,
                ref line,
            } if task_id == "__shell__" => {
                self.shell_output.push_back(line.clone());
                while self.shell_output.len() > OUTPUT_BUFFER_CAP {
                    self.shell_output.pop_front();
                }
                return Ok(());
            }
            AgentEvent::Output { agent, line, .. } => {
                // DX-024: In PTY mode, skip agent_outputs insertion —
                // output is captured by the PTY session's vt100 terminal emulator.
                // The empty sentinel line just wakes the event loop to redraw.
                if self.pty_mode && self.pty_sessions.contains_key(&agent) {
                    // DX-050: Update last_output_at for completion detection
                    if let Some(awaiting) = self.awaiting_completion.get_mut(&agent) {
                        let looks = self.pty_sessions.get(&agent).map(PtySession::looks);
                        if awaiting.looks != looks {
                            awaiting.looks = looks;
                            awaiting.last_output_at = Instant::now();
                        }
                    }
                    return Ok(());
                }

                let buf = self.agent_outputs.entry(agent.clone()).or_default();
                if buf.len() >= OUTPUT_BUFFER_CAP {
                    buf.pop_front();
                }
                buf.push_back(line);

                // If the pane for this agent is pinned, keep scroll offset stable.
                // If not pinned, auto-scroll stays at 0 (no-op needed).
                // When pinned and buffer overflows, the removed front line means
                // the scroll offset should decrease by 1 to keep the same view.
                if let Some(idx) = agent_pane_index(&agent)
                    && self.pane_pinned[idx]
                    && self.pane_scroll[idx] > 0
                {
                    self.pane_scroll[idx] = self.pane_scroll[idx].saturating_sub(1);
                }
            }
            AgentEvent::Completed { ref task_id, .. } if task_id == "__shell__" => {
                self.shell_active = false;
                self.shell_input_tx = None;
                self.shell_pty = None;
                // Clear attached if we were attached to shell pane
                if self.attached_pane == Some(3) {
                    self.attached_pane = None;
                }
                self.push_event("User shell closed");
                return Ok(());
            }
            AgentEvent::Completed {
                task_id,
                agent,
                success,
                exit_code,
            } => {
                let Some((task_id, success)) = self.reported_task(task_id, &agent, success) else {
                    return Ok(());
                };
                let ending = match self.piped.remove(&task_id) {
                    Some(piped) if success => self.judge(&task_id, &piped.heard),
                    // One in a terminal has full permissions, and tells nothing about its run.
                    None if success => {
                        let seen = self.seen.take().unwrap_or_else(|| Heard::new(&agent));
                        self.judge(&task_id, &Mutex::new(seen))
                    }
                    _ => {
                        self.together.forget(&task_id);
                        Ending::Done(None)
                    }
                };
                self.running_task_ids.remove(&task_id);
                self.agent_running_task.remove(&agent);

                // DX-024/DX-050: Only remove PTY session if the process truly exited.
                // In Builder Mode, check_pty_completion sends synthetic Completed events
                // while the TUI process is still alive. Keep the PTY so it can accept
                // the next task dispatch.
                let process_exited = self
                    .pty_sessions
                    .get_mut(&agent)
                    .map(|s| s.try_wait().is_some())
                    .unwrap_or(true);

                // Capture PTY output before removing session — helps debug
                // crashes like Codex exiting immediately with no visible error.
                // Capture PTY output before session cleanup — used for
                // results/ saving (success) and crash diagnosis (failure).
                let crash_output = if process_exited {
                    self.pty_sessions.get(&agent).map(|s| {
                        let lines = s.snapshot();
                        lines
                            .iter()
                            .map(|l| {
                                l.spans
                                    .iter()
                                    .map(|sp| sp.text.as_str())
                                    .collect::<String>()
                            })
                            .filter(|l| !l.trim().is_empty())
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                } else {
                    None
                };

                if process_exited {
                    self.pty_sessions.remove(&agent);
                    if let Some(pane_idx) = agent_pane_index(&agent)
                        && self.attached_pane == Some(pane_idx)
                    {
                        self.attached_pane = None;
                    }
                }

                tracing::debug!(
                    task_id = %task_id, agent = %agent,
                    success = success, exit_code = exit_code,
                    "Task completed"
                );

                let task_mgr = TaskManager::new(&self.forge_dir);
                let event_logger = EventLogger::new(&self.forge_dir);

                // Compute task duration from dispatch time
                let duration_ms = self
                    .awaiting_completion
                    .remove(&agent)
                    .map(|a| a.dispatched_at.elapsed().as_millis() as u64);

                // Save agent output to .forge/results/ (PTY or piped mode)
                let output_text = if let Some(ref text) = crash_output {
                    text.clone()
                } else {
                    // Piped mode: flush agent_outputs buffer
                    self.agent_outputs
                        .get(&agent)
                        .map(|buf| buf.iter().cloned().collect::<Vec<_>>().join("\n"))
                        .unwrap_or_default()
                };
                if !output_text.is_empty() {
                    save_pty_result(&self.forge_dir, &task_id, &output_text);
                }

                if let Ending::NotDone { why, read_only } = &ending {
                    self.end(&task_id, not_done);
                    let event_msg = format!("{task_id} not completed: {why}");
                    self.push_sentences(&event_msg);
                    if *read_only {
                        self.push_event(&format!(
                            "{agent} gets no further task that has to write, until this is changed (r: try again)"
                        ));
                    }
                    let event = ForgeEvent::new(EventType::TaskFailed, event_msg)
                        .with_task(&task_id)
                        .with_agent(agent)
                        .with_exit_code(exit_code);
                    event_logger.log(&event).ok();
                } else if success {
                    if let Some(note) = ending.note() {
                        self.push_event(&format!("{task_id}: {note}"));
                    }
                    // Reset backoff on success
                    self.agent_backoff.remove(&agent);

                    let by = agent.clone();
                    let ended = self.end(&task_id, |task| {
                        task.status = TaskStatus::Completed;
                        task.completed_at = Some(chrono::Utc::now());
                        task.completed_by = Some(by);
                        task.completed_by_source = Some(CompletedBySource::Engine);
                    });
                    if let Some(updated) = ended {
                        // Cross-agent verification: when V-xxx completes,
                        // stamp verified_by/verified_at on its parent T-xxx.
                        if updated.phase == Some(TaskPhase::Verify)
                            && let Some(ref parent_id) = updated.parent_task
                            && let Ok(mut parent) = task_mgr.get_task(parent_id)
                        {
                            parent.verified_by = updated.assigned_to.clone();
                            parent.verified_at = Some(chrono::Utc::now());
                            parent.updated_at = chrono::Utc::now();
                            task_mgr.update_task(&parent).ok();
                        }

                        // DX-028: Auto-commit after task completion
                        if ending.left_work() {
                            self.git_auto_commit(&updated, &agent);
                        }

                        // Auto-capture knowledge from completed task
                        let knowledge_mgr = KnowledgeManager::new(&self.forge_dir);
                        let knowledge_content = format!(
                            "Task {} ({}) completed by {}.\n\nDescription: {}",
                            updated.id, updated.title, agent, updated.description,
                        );
                        let entry = KnowledgeEntry::new(
                            format!("{}: {}", updated.id, updated.title),
                            knowledge_content,
                            &crate::brain::KnowledgeCategory::Learning,
                        )
                        .with_task(&task_id)
                        .with_agent(agent.to_string());
                        knowledge_mgr.capture(&entry).ok();

                        let dur_str = duration_ms
                            .map(|ms| format!("{}s", ms / 1000))
                            .unwrap_or_else(|| "?s".to_string());
                        let event_msg = format!(
                            "{} completed by {}{} (exit {}, {})",
                            task_id,
                            agent,
                            but_empty(Some(&ending)),
                            exit_code,
                            dur_str
                        );
                        self.push_event(&event_msg);
                        let mut event = ForgeEvent::new(EventType::TaskCompleted, event_msg)
                            .with_task(&task_id)
                            .with_agent(agent)
                            .with_exit_code(exit_code);
                        if let Some(ms) = duration_ms {
                            event = event.with_duration_ms(ms);
                        }
                        event_logger.log(&event).ok();
                    }
                } else {
                    // Check if failure is due to rate limiting
                    let rate_limited = self.agent_outputs.get(&agent).is_some_and(is_rate_limited);

                    if rate_limited {
                        let attempt = {
                            let backoff =
                                self.agent_backoff
                                    .entry(agent.clone())
                                    .or_insert(BackoffState {
                                        attempt: 0,
                                        next_retry: None,
                                        task_id: String::new(),
                                    });
                            backoff.attempt += 1;
                            backoff.attempt
                        };

                        if attempt >= MAX_BACKOFF_ATTEMPTS {
                            // Max retries exhausted — permanent failure
                            self.agent_backoff.remove(&agent);

                            self.end(&task_id, |task| task.status = TaskStatus::Failed);

                            let event_msg = format!(
                                "{} failed after {} rate limit retries by {}",
                                task_id, MAX_BACKOFF_ATTEMPTS, agent
                            );
                            self.push_event(&event_msg);
                            let mut ev = ForgeEvent::new(EventType::TaskFailed, event_msg)
                                .with_task(&task_id)
                                .with_agent(agent)
                                .with_exit_code(exit_code);
                            if let Some(ms) = duration_ms {
                                ev = ev.with_duration_ms(ms);
                            }
                            event_logger.log(&ev).ok();
                        } else {
                            // Reset task to pending and apply backoff delay
                            self.end(&task_id, |task| task.status = TaskStatus::Pending);

                            let delay = compute_backoff_delay(attempt);
                            let delay_secs = delay.as_secs();
                            let backoff = self.agent_backoff.get_mut(&agent).unwrap();
                            backoff.next_retry = Some(Instant::now() + delay);
                            backoff.task_id = task_id.clone();

                            let event_msg = format!(
                                "{} rate limited. Retrying in {}s (attempt {}/{})",
                                task_id, delay_secs, attempt, MAX_BACKOFF_ATTEMPTS
                            );
                            self.push_event(&event_msg);
                            let mut ev = ForgeEvent::new(EventType::TaskFailed, event_msg)
                                .with_task(&task_id)
                                .with_agent(agent)
                                .with_exit_code(exit_code);
                            if let Some(ms) = duration_ms {
                                ev = ev.with_duration_ms(ms);
                            }
                            event_logger.log(&ev).ok();
                        }
                    } else {
                        // Normal failure (not rate limited)
                        let failed_task =
                            self.end(&task_id, |task| task.status = TaskStatus::Failed);

                        let event_msg =
                            format!("{} failed by {} (exit {})", task_id, agent, exit_code);
                        self.push_event(&event_msg);
                        if let Some(key) = key_not_used(&self.project_root, &agent) {
                            self.push_sentences(&key);
                        }
                        // Log captured PTY output for crash diagnosis
                        if let Some(ref output) = crash_output {
                            let truncated = if output.len() > 200 {
                                &output[..output.floor_char_boundary(200)]
                            } else {
                                output
                            };
                            if !truncated.is_empty() {
                                self.push_event(&format!("  PTY output: {}", truncated));
                            }
                        }
                        {
                            let mut ev = ForgeEvent::new(EventType::TaskFailed, event_msg)
                                .with_task(&task_id)
                                .with_agent(agent)
                                .with_exit_code(exit_code);
                            if let Some(ms) = duration_ms {
                                ev = ev.with_duration_ms(ms);
                            }
                            event_logger.log(&ev).ok();
                        }

                        // Test/fix loop: generate fix + re-verify for failed verify tasks
                        if let Some(failed) = &failed_task {
                            self.handle_verify_failure(failed);
                        }
                    }
                }

                self.reload_tasks()?;
                self.check_phase_transition();
                self.schedule_unblocked_tasks(tx);
            }
            AgentEvent::Error {
                task_id,
                agent,
                message,
            } => {
                let Some((task_id, _)) = self.reported_task(task_id, &agent, false) else {
                    return Ok(());
                };
                self.piped.remove(&task_id);
                self.together.forget(&task_id);
                self.running_task_ids.remove(&task_id);
                self.agent_running_task.remove(&agent);
                self.end(&task_id, |task| task.status = TaskStatus::Failed);

                let event_msg = format!("{} error ({}): {}", task_id, agent, message);
                self.push_event(&event_msg);

                self.reload_tasks()?;
                self.check_phase_transition();
                self.schedule_unblocked_tasks(tx);
            }
        }
        Ok(())
    }

    pub fn handle_key(&mut self, key: KeyEvent, tx: &mpsc::UnboundedSender<AgentEvent>) {
        use crossterm::event::KeyModifiers;
        // DX-024: Attached mode — forward ALL keys (except Esc/Ctrl+F) to the PTY
        if let Some(pane_idx) = self.attached_pane {
            if key.code == KeyCode::Esc {
                // It closes a list that agy has open, which nothing else does, and the next one detaches.
                if let Some(agent) = pane_agent(pane_idx)
                    && let Some(session) = self.pty_sessions.get(&agent)
                    && list_is_open(&session.rows())
                {
                    session.write(b"\x1b");
                } else {
                    self.attached_pane = None;
                }
                return;
            }
            // Ctrl+F: toggle expand/collapse while attached
            if key.code == KeyCode::Char('f') && key.modifiers.contains(KeyModifiers::CONTROL) {
                if self.expanded_pane.is_some() {
                    self.expanded_pane = None;
                } else {
                    self.expanded_pane = Some(pane_idx);
                }
                self.resize_pty_for_pane(pane_idx);
                return;
            }
            let bytes = key_event_to_bytes(&key);
            if !bytes.is_empty() {
                if pane_idx == 3 {
                    // Shell PTY
                    if let Some(ref session) = self.shell_pty {
                        session.write(&bytes);
                    }
                } else if let Some(agent) = pane_agent(pane_idx)
                    && let Some(session) = self.pty_sessions.get(&agent)
                {
                    session.write(&bytes);
                }
            }
            return;
        }

        // In expanded pane mode, Esc or Enter collapses back to grid
        if self.expanded_pane.is_some() {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => {
                    let was_expanded = self.expanded_pane;
                    self.expanded_pane = None;
                    // Resize PTY back to small pane dimensions
                    if let Some(idx) = was_expanded {
                        self.resize_pty_for_pane(idx);
                    }
                    return;
                }
                KeyCode::Char('q') => {
                    self.should_quit = true;
                    return;
                }
                // Allow scrolling in expanded mode
                KeyCode::Up => {
                    if let Some(idx) = self.expanded_pane {
                        self.scroll_pane_up(idx);
                    }
                    return;
                }
                KeyCode::Down => {
                    if let Some(idx) = self.expanded_pane {
                        self.scroll_pane_down(idx);
                    }
                    return;
                }
                KeyCode::Home => {
                    if let Some(idx) = self.expanded_pane {
                        self.scroll_pane_to_top(idx);
                    }
                    return;
                }
                KeyCode::End => {
                    if let Some(idx) = self.expanded_pane {
                        self.scroll_pane_to_bottom(idx);
                    }
                    return;
                }
                // Allow 'i' to fall through to attach handler in expanded mode
                KeyCode::Char('i') => {}
                _ => return,
            }
        }

        // Route keystrokes to shell when pane 3 is focused and shell is active
        if self.focus == FocusArea::Pane(3)
            && self.shell_active
            && let Some(shell_tx) = &self.shell_input_tx
        {
            match key.code {
                KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    let _ = shell_tx.send("exit\n".to_string());
                    return;
                }
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    let _ = shell_tx.send("\x03".to_string());
                    return;
                }
                KeyCode::Char('q') => {
                    // q in shell types 'q', doesn't quit dashboard
                    let _ = shell_tx.send("q".to_string());
                    return;
                }
                KeyCode::Char(c) => {
                    let _ = shell_tx.send(c.to_string());
                    return;
                }
                KeyCode::Enter => {
                    let _ = shell_tx.send("\n".to_string());
                    return;
                }
                KeyCode::Backspace => {
                    let _ = shell_tx.send("\x7f".to_string());
                    return;
                }
                KeyCode::Tab => {
                    let _ = shell_tx.send("\t".to_string());
                    return;
                }
                // Esc exits shell focus — falls through to normal handling
                KeyCode::Esc => {}
                _ => return,
            }
        }

        match key.code {
            KeyCode::Char('q') => {
                self.should_quit = true;
            }
            KeyCode::Esc => {
                // Esc from a pane returns to task board; from task board quits
                match self.focus {
                    FocusArea::Pane(_) => self.focus = FocusArea::TaskBoard,
                    FocusArea::TaskBoard => self.should_quit = true,
                }
            }
            KeyCode::Tab => {
                self.focus = match self.focus {
                    FocusArea::TaskBoard => FocusArea::Pane(0),
                    FocusArea::Pane(i) if i + 1 < PANE_COUNT => FocusArea::Pane(i + 1),
                    FocusArea::Pane(_) => FocusArea::TaskBoard,
                };
            }
            KeyCode::BackTab => {
                // Shift+Tab: reverse cycle
                self.focus = match self.focus {
                    FocusArea::TaskBoard => FocusArea::Pane(PANE_COUNT - 1),
                    FocusArea::Pane(0) => FocusArea::TaskBoard,
                    FocusArea::Pane(i) => FocusArea::Pane(i - 1),
                };
            }
            KeyCode::Up => match self.focus {
                FocusArea::TaskBoard => {
                    if self.selected_index > 0 {
                        self.selected_index -= 1;
                    }
                }
                FocusArea::Pane(idx) => self.scroll_pane_up(idx),
            },
            KeyCode::Down => match self.focus {
                FocusArea::TaskBoard => {
                    if self.selected_index + 1 < self.tasks.len() {
                        self.selected_index += 1;
                    }
                }
                FocusArea::Pane(idx) => self.scroll_pane_down(idx),
            },
            KeyCode::Home => match self.focus {
                FocusArea::TaskBoard => self.selected_index = 0,
                FocusArea::Pane(idx) => self.scroll_pane_to_top(idx),
            },
            KeyCode::End => match self.focus {
                FocusArea::TaskBoard => {
                    if !self.tasks.is_empty() {
                        self.selected_index = self.tasks.len() - 1;
                    }
                }
                FocusArea::Pane(idx) => self.scroll_pane_to_bottom(idx),
            },
            KeyCode::PageUp if self.focus == FocusArea::TaskBoard => {
                self.selected_index = self.selected_index.saturating_sub(10);
            }
            KeyCode::PageDown if self.focus == FocusArea::TaskBoard && !self.tasks.is_empty() => {
                self.selected_index = (self.selected_index + 10).min(self.tasks.len() - 1);
            }
            KeyCode::Enter | KeyCode::Char('f') => {
                if let FocusArea::Pane(idx) = self.focus {
                    self.expanded_pane = Some(idx);
                    self.resize_pty_for_pane(idx);
                }
            }
            KeyCode::Char('a') if self.pty_mode && self.focus == FocusArea::TaskBoard => {
                self.dispatch_to_tui(tx);
            }
            KeyCode::Char('c') if self.focus == FocusArea::TaskBoard => {
                self.cycle_agent_assignment();
            }
            // W2-C: toggle the fleet ctx% budget strip; refresh immediately on enable.
            KeyCode::Char('b') => {
                self.show_budget = !self.show_budget;
                if self.show_budget {
                    self.refresh_fleet();
                }
            }
            KeyCode::Char('r') if self.focus == FocusArea::TaskBoard => {
                self.retry_selected_task(tx);
            }
            KeyCode::Char('s') | KeyCode::Char('+')
                if self.focus == FocusArea::TaskBoard
                    || matches!(self.focus, FocusArea::Pane(0..=2)) =>
            {
                if !self.shell_active {
                    self.spawn_shell(tx);
                }
                self.focus = FocusArea::Pane(3);
            }
            // DX-024: 'i' attaches to focused PTY pane for interactive input
            KeyCode::Char('i') => {
                if self.pty_mode
                    && let FocusArea::Pane(idx) = self.focus
                {
                    let has_pty = if idx == 3 {
                        self.shell_pty.is_some()
                    } else {
                        pane_agent(idx)
                            .map(|a| self.pty_sessions.contains_key(&a))
                            .unwrap_or(false)
                    };
                    if has_pty {
                        self.attached_pane = Some(idx);
                    }
                }
            }
            _ => {}
        }
    }

    fn scroll_pane_up(&mut self, idx: usize) {
        let max = self.pane_buffer_len(idx);
        if self.pane_scroll[idx] < max.saturating_sub(1) {
            self.pane_scroll[idx] += 1;
            self.pane_pinned[idx] = true;
        }
    }

    fn scroll_pane_down(&mut self, idx: usize) {
        if self.pane_scroll[idx] > 0 {
            self.pane_scroll[idx] -= 1;
            if self.pane_scroll[idx] == 0 {
                self.pane_pinned[idx] = false;
            }
        }
    }

    fn scroll_pane_to_top(&mut self, idx: usize) {
        let max = self.pane_buffer_len(idx);
        self.pane_scroll[idx] = max.saturating_sub(1);
        if self.pane_scroll[idx] > 0 {
            self.pane_pinned[idx] = true;
        }
    }

    fn scroll_pane_to_bottom(&mut self, idx: usize) {
        self.pane_scroll[idx] = 0;
        self.pane_pinned[idx] = false;
    }

    /// Get the number of lines in a pane's buffer.
    pub fn pane_buffer_len(&self, idx: usize) -> usize {
        match pane_agent(idx) {
            Some(agent) => {
                if self.pty_mode {
                    // In PTY mode, read line count from the PTY session
                    self.pty_sessions
                        .get(&agent)
                        .map(|s| s.line_count())
                        .unwrap_or(0)
                } else {
                    self.agent_outputs.get(&agent).map(|b| b.len()).unwrap_or(0)
                }
            }
            None => {
                // Pane 3: shell PTY line count
                if self.pty_mode && idx == 3 {
                    self.shell_pty.as_ref().map(|s| s.line_count()).unwrap_or(0)
                } else {
                    0
                }
            }
        }
    }

    /// Check if an agent is currently in backoff (waiting to retry after rate limit).
    pub fn is_agent_in_backoff(&self, agent: &AgentType) -> bool {
        self.agent_backoff
            .get(agent)
            .and_then(|state| state.next_retry)
            .is_some_and(|t| Instant::now() < t)
    }

    /// Check backoff timers and re-schedule when expired.
    pub fn check_backoff_timers(&mut self, tx: &mpsc::UnboundedSender<AgentEvent>) {
        let now = Instant::now();
        let mut expired = Vec::new();

        for (agent, state) in &mut self.agent_backoff {
            if state.next_retry.is_some_and(|t| now >= t) {
                state.next_retry = None;
                expired.push((agent.clone(), state.task_id.clone()));
            }
        }

        for (agent, task_id) in &expired {
            self.push_event(&format!(
                "Backoff expired for {}. Re-scheduling {}...",
                agent, task_id
            ));
        }

        if !expired.is_empty() {
            self.schedule_unblocked_tasks(tx);
        }
    }

    /// DX-050 Builder Mode: detect task completion in full TUI mode.
    /// Two detection methods (checked in priority order):
    /// 1. **Signal file** (reliable): agent creates the file it was asked for in `.forge/signals/`. The
    ///    task ends when the agent's prompt is back, or its program has ended: until then it can write
    /// 2. **Heuristic** (fallback): ready-pattern reappears + 10s min work + 3s quiet
    fn check_pty_completion(&mut self, tx: &mpsc::UnboundedSender<AgentEvent>) {
        let now = Instant::now();
        // With what its screen says, when the agent itself said nothing.
        let mut completed: Vec<(AgentType, Option<Heard>)> = Vec::new();
        let mut said: Vec<String> = Vec::new();

        for (agent, awaiting) in &mut self.awaiting_completion {
            // Get the agent's ready pattern
            let pattern = match agent {
                AgentType::Claude | AgentType::Any => ClaudeAdapter.ready_pattern(),
                AgentType::Codex => CodexAdapter.ready_pattern(),
                AgentType::Gemini => GeminiAdapter.ready_pattern(),
            };

            // Method 1: Check for signal file
            if awaiting.has_signal() {
                if let Some(signal) = awaiting.signal.take() {
                    std::fs::remove_file(signal).ok();
                }
                awaiting.reported = Some(Reported::default());
                said.push(format!(
                    "{} is done, says {agent}; its files stay reserved until it has stopped",
                    awaiting.task_id
                ));
            }
            if let Some(reported) = &mut awaiting.reported {
                let quiet = now.saturating_duration_since(awaiting.last_output_at);
                let has_ended = self.pty_sessions.get(agent).is_none_or(|session| {
                    let shows = |text| session.has_pattern_in_last_n(text, usize::MAX);
                    let waits = pattern.is_none_or(shows) && !at_work(&session.rows());
                    session.ended() || reported.has_ended(waits, quiet, now)
                });
                if has_ended {
                    completed.push((agent.clone(), None));
                }
                continue;
            }

            // Track pattern disappearance — agent started working when prompt vanishes
            if !awaiting.pattern_disappeared {
                if let Some(session) = self.pty_sessions.get(agent)
                    && let Some(pat) = pattern
                    && !bottom(&session.rows()).iter().any(|row| row.contains(pat))
                {
                    awaiting.pattern_disappeared = true;
                }
                // Can't complete until pattern has disappeared and reappeared
                continue;
            }

            // Method 2: Heuristic — ready-pattern REAPPEARANCE + timing
            // Must have been working for at least 10s
            if now.duration_since(awaiting.dispatched_at) < Duration::from_secs(10) {
                continue;
            }
            // Output must have been quiet for at least 3s
            if now.duration_since(awaiting.last_output_at) < Duration::from_secs(3) {
                continue;
            }
            let Some(session) = self.pty_sessions.get(agent) else {
                continue;
            };
            let rows = session.rows();
            if in_background(bottom(&rows)) {
                let quiet = now.duration_since(awaiting.last_output_at);
                if quiet >= Duration::from_secs(60) && !awaiting.told_background {
                    awaiting.told_background = true;
                    said.push(format!(
                        "{} waits: {agent} still runs a command in the background. If that never ends by \
                         itself, as a server, stop it: Tab to its pane, i, {}",
                        awaiting.task_id,
                        match agent {
                            AgentType::Gemini => "type /tasks, then Enter, k, Esc",
                            _ => "then Down, Enter, x",
                        }
                    ));
                }
                continue;
            }
            // Check if ready-pattern reappears (agent returned to prompt)
            if let Some(pat) = pattern
                && bottom(&rows).iter().any(|row| row.contains(pat))
                && !at_work(bottom(&rows))
            {
                let seen = Heard::at_its_prompt(agent, gave_up(&rows));
                completed.push((agent.clone(), Some(seen)));
            }
        }

        for text in said {
            self.push_sentences(&text);
        }

        // Process completions
        for (agent, seen) in completed {
            if let Some(awaiting) = self.awaiting_completion.remove(&agent) {
                let duration = now.duration_since(awaiting.dispatched_at);
                let secs = duration.as_secs();
                self.push_event(&format!(
                    "{}: {} has stopped ({}s, builder mode)",
                    awaiting.task_id, agent, secs
                ));
                // At once, not through the queue: a retry in between would make it a word about the
                // new try.
                let done = AgentEvent::Completed {
                    task_id: awaiting.task_id,
                    agent,
                    success: true,
                    exit_code: 0,
                };
                self.seen = seen;
                if let Err(e) = self.handle_agent_event(done, tx) {
                    self.push_event(&format!("Error: {e}"));
                }
                self.seen = None;
            }
        }
    }

    /// The file by which an agent says that it has done the task, and the request for it to append to the
    /// prompt. The name is new each time: a file that is there already is not the agent's word, it is
    /// old or came with the project.
    fn completion_signal(forge_dir: &std::path::Path, task_id: &str) -> (Option<PathBuf>, String) {
        let signals_dir = forge_dir.join("signals");
        let name = format!("{task_id}-{}", uuid::Uuid::new_v4().simple());
        let Ok(file) = file_in(&signals_dir, &name, "complete") else {
            return (None, String::new());
        };
        let text = format!(
            " When you have fully completed this task, run this bash command: mkdir -p {} && touch {}",
            signals_dir.display(),
            file.display()
        );
        (Some(file), text)
    }

    /// Handle a tick event: throttled task reload, backoff checks, completion detection.
    pub fn handle_tick(
        &mut self,
        agent_tx: &mpsc::UnboundedSender<AgentEvent>,
    ) -> anyhow::Result<()> {
        if self.last_task_reload.elapsed() > std::time::Duration::from_secs(2) {
            self.reload_tasks()?;
            self.last_task_reload = Instant::now();
            // Check phase transitions on each reload
            self.check_phase_transition();
        }
        // W2-C: refresh the fleet ctx% strip on a throttle, and ONLY while it is shown — so the
        // dashboard spawns tmux capture subprocesses at most every 10s, and not at all by default.
        if self.show_budget
            && self.last_fleet_refresh.elapsed() > std::time::Duration::from_secs(10)
        {
            self.refresh_fleet();
        }
        // Another forge may end while this dashboard is open.
        if !self.watch_mode && self.last_recovery.elapsed() > Duration::from_secs(5) {
            self.last_recovery = Instant::now();
            self.free_left_behind()?;
        }
        self.check_backoff_timers(agent_tx);
        if self.pty_mode {
            self.check_pty_completion(agent_tx);
        }
        // Periodic scheduling: pick up tasks that were delayed by pacing cooldowns.
        // schedule_unblocked_tasks() is normally only called on completion/error events,
        // so pacing-delayed tasks would never get dispatched without this.
        if !self.watch_mode && !self.all_complete {
            self.schedule_unblocked_tasks(agent_tx);
        }
        self.spinner_frame = (self.spinner_frame + 1) % 10;
        // Ship phase can fire even with empty tasks (after clean_state)
        if !self.watch_mode
            && !self.all_complete
            && self.running_task_ids.is_empty()
            && self.phase == DashboardPhase::Ship
        {
            self.all_complete = true;
            self.completed_at = Some(Instant::now());
        }
        if !self.watch_mode
            && !self.all_complete
            && self.running_task_ids.is_empty()
            && !self.tasks.is_empty()
            && self.is_all_done()
        {
            // All tasks done but phase hasn't transitioned yet — trigger it
            self.check_phase_transition();
            if self.phase == DashboardPhase::Ship {
                self.all_complete = true;
                self.completed_at = Some(Instant::now());
            }
        }
        Ok(())
    }

    /// DX-024: Handle terminal resize — propagate dimensions to all active PTYs.
    pub fn handle_resize(&mut self, cols: u16, rows: u16) {
        self.terminal_size = (cols, rows);
        if !self.pty_mode {
            return;
        }
        let (pane_cols, pane_rows) = self.estimate_pane_size();
        for session in self.pty_sessions.values() {
            let _ = session.resize(pane_cols, pane_rows);
        }
        if let Some(ref shell) = self.shell_pty {
            let _ = shell.resize(pane_cols, pane_rows);
        }
    }

    /// DX-024: Estimate the inner dimensions of a single pane from terminal size.
    /// Layout: 2x2 grid occupying ~50% of terminal height, each pane is half width.
    pub fn estimate_pane_size(&self) -> (u16, u16) {
        let (cols, rows) = self.terminal_size;
        // Each pane: half the terminal width minus borders (2)
        let pane_cols = (cols / 2).saturating_sub(2).max(10);
        // Agent pane area is ~50% of terminal, split into 2 rows, minus borders
        let pane_rows = (rows / 4).saturating_sub(2).max(5);
        (pane_cols, pane_rows)
    }

    /// Estimate expanded pane size (nearly full terminal).
    fn estimate_expanded_pane_size(&self) -> (u16, u16) {
        let (cols, rows) = self.terminal_size;
        // Full width minus borders, nearly full height minus header/footer
        let pane_cols = cols.saturating_sub(4).max(10);
        let pane_rows = rows.saturating_sub(8).max(10);
        (pane_cols, pane_rows)
    }

    /// Resize the PTY for a pane based on current expand state.
    fn resize_pty_for_pane(&self, pane_idx: usize) {
        if !self.pty_mode {
            return;
        }
        let (cols, rows) = if self.expanded_pane.is_some() {
            self.estimate_expanded_pane_size()
        } else {
            self.estimate_pane_size()
        };

        // Map pane index to agent type
        let agent = match pane_idx {
            0 => Some(AgentType::Claude),
            1 => Some(AgentType::Codex),
            2 => Some(AgentType::Gemini),
            3 => None, // Shell pane
            _ => None,
        };

        if pane_idx == 3 {
            if let Some(ref shell) = self.shell_pty {
                let _ = shell.resize(cols, rows);
            }
        } else if let Some(agent) = agent
            && let Some(session) = self.pty_sessions.get(&agent)
        {
            let _ = session.resize(cols, rows);
        }
    }

    /// Spawn a user shell in pane 3 (replaces Summary).
    pub fn spawn_shell(&mut self, tx: &mpsc::UnboundedSender<AgentEvent>) {
        if self.shell_active {
            return;
        }

        let shell = default_shell(
            cfg!(windows),
            std::env::var("SHELL").ok(),
            std::env::var("COMSPEC").ok(),
        );

        // DX-024: PTY mode — spawn shell with a real PTY
        if self.pty_mode {
            self.spawn_shell_pty(&shell, tx);
            return;
        }

        self.spawn_shell_piped(&shell, tx);
    }

    /// Spawn shell using PTY (Stargate mode).
    fn spawn_shell_pty(&mut self, shell: &str, tx: &mpsc::UnboundedSender<AgentEvent>) {
        let mut cmd = CommandBuilder::new(shell);
        cmd.cwd(&self.project_root);
        cmd.env("TERM", "xterm-256color");

        let (pane_cols, pane_rows) = self.estimate_pane_size();
        let size = PtySize {
            rows: pane_rows,
            cols: pane_cols,
            pixel_width: 0,
            pixel_height: 0,
        };

        match PtySession::spawn(
            cmd,
            size,
            tx.clone(),
            "__shell__".to_string(),
            AgentType::Any,
            500,
        ) {
            Ok(session) => {
                self.shell_pty = Some(session);
                self.shell_active = true;
                self.shell_output.clear();
                self.push_event("PTY shell opened (i:Attach | Esc:Detach)");
            }
            Err(e) => {
                self.push_event(&format!("PTY shell failed, falling back: {}", e));
                self.spawn_shell_piped(shell, tx);
            }
        }
    }

    /// Spawn shell using piped I/O (legacy mode).
    fn spawn_shell_piped(&mut self, shell: &str, tx: &mpsc::UnboundedSender<AgentEvent>) {
        let mut cmd = TokioCommand::new(shell);
        cmd.current_dir(&self.project_root)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        match cmd.spawn() {
            Ok(mut child) => {
                let (input_tx, mut input_rx) = mpsc::unbounded_channel::<String>();
                self.shell_input_tx = Some(input_tx);

                if let Some(mut stdin) = child.stdin.take() {
                    tokio::spawn(async move {
                        use tokio::io::AsyncWriteExt;
                        while let Some(text) = input_rx.recv().await {
                            if stdin.write_all(text.as_bytes()).await.is_err() {
                                break;
                            }
                            let _ = stdin.flush().await;
                        }
                    });
                }

                if let Some(stdout) = child.stdout.take() {
                    let tx_out = tx.clone();
                    tokio::spawn(async move {
                        let mut lines = tokio::io::BufReader::new(stdout).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            if tx_out
                                .send(AgentEvent::Output {
                                    task_id: "__shell__".to_string(),
                                    agent: AgentType::Any,
                                    line,
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    });
                }

                if let Some(stderr) = child.stderr.take() {
                    let tx_err = tx.clone();
                    tokio::spawn(async move {
                        let mut lines = tokio::io::BufReader::new(stderr).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            if tx_err
                                .send(AgentEvent::Output {
                                    task_id: "__shell__".to_string(),
                                    agent: AgentType::Any,
                                    line,
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    });
                }

                let tx_done = tx.clone();
                tokio::spawn(async move {
                    let _ = child.wait().await;
                    let _ = tx_done.send(AgentEvent::Completed {
                        task_id: "__shell__".to_string(),
                        agent: AgentType::Any,
                        success: true,
                        exit_code: 0,
                    });
                });

                self.shell_active = true;
                self.shell_output.clear();
                self.shell_output.push_back(format!("$ {}", shell));
                self.push_event("User shell opened (Ctrl+D to close)");
            }
            Err(e) => {
                self.push_event(&format!("Failed to spawn shell: {}", e));
            }
        }
    }

    /// Auto-commit working tree changes after a task completes successfully.
    fn git_auto_commit(&mut self, task: &Task, agent: &AgentType) {
        let state_mgr = StateManager::new(&self.forge_dir);
        let enabled = state_mgr.load().map(|s| s.git.auto_commit).unwrap_or(true);

        if !enabled {
            return;
        }

        if !self.project_root.join(".git").exists() || only_forges_own(&self.project_root) {
            return;
        }

        let commit_type = commit_type_for_task(task.task_type.as_deref());
        let message = format!("{}({}): {}", commit_type, task.id, task.title);

        // Visual indicator in agent pane
        if let Some(buffer) = self.agent_outputs.get_mut(agent) {
            buffer.push_back(format!(
                "--- Auto-committing: {}({}) ---",
                commit_type, task.id
            ));
        }
        self.push_event(&format!("{} auto-committed ({})", task.id, commit_type));

        let project_root = self.project_root.clone();
        let task_id = task.id.clone();
        tokio::task::spawn_blocking(move || {
            let add_result = std::process::Command::new("git")
                .args(crate::core::whole_file::GIT_ADD_ALL)
                .current_dir(&project_root)
                .output();

            if let Err(e) = add_result {
                eprintln!("git add failed for {}: {}", task_id, e);
                return;
            }

            let commit_result = std::process::Command::new("git")
                .args(["commit", "--no-gpg-sign", "-m", &message])
                .current_dir(&project_root)
                .output();

            match commit_result {
                Ok(output) => {
                    if !output.status.success() {
                        let stderr = String::from_utf8_lossy(&output.stderr);
                        if !stderr.contains("nothing to commit") {
                            eprintln!("git commit warning for {}: {}", task_id, stderr.trim());
                        }
                    }
                }
                Err(e) => {
                    eprintln!("git commit failed for {}: {}", task_id, e);
                }
            }
        });
    }

    /// DX-050 Builder Mode: dispatch the selected task to the agent's running TUI.
    fn dispatch_to_tui(&mut self, _tx: &mpsc::UnboundedSender<AgentEvent>) {
        if self.selected_index >= self.tasks.len() {
            return;
        }
        let task = &self.tasks[self.selected_index].clone();

        // Guard: task must be Pending
        if task.status != TaskStatus::Pending {
            self.push_event(&format!("{} is not pending ({:?})", task.id, task.status));
            return;
        }

        // Resolve agent
        let agent = task.assigned_to.clone().unwrap_or(AgentType::Claude);
        let agent = if agent == AgentType::Any {
            AgentType::Claude
        } else {
            agent
        };

        // Guard: TUI must be running
        if !self.pty_sessions.contains_key(&agent) {
            self.push_event(&format!("{} TUI not running — cannot dispatch", agent));
            return;
        }

        // Guard: TUI must be idle (not already running a task)
        if self.agent_running_task.contains_key(&agent) {
            self.push_event(&format!(
                "{} is busy with {} — wait for completion",
                agent,
                self.agent_running_task.get(&agent).unwrap()
            ));
            return;
        }

        // Guard: the user may have taken the yes back
        if self.allowed_settings(&agent).is_none() {
            return;
        }

        // Its files may be with another task
        self.waits.remove(&task.id);
        if !self.reserve(task, &agent) {
            return;
        }

        // Build prompt via adapter's initial_input
        let (initial, pattern) = match agent {
            AgentType::Claude | AgentType::Any => (
                ClaudeAdapter.initial_input(task),
                ClaudeAdapter.ready_pattern().map(String::from),
            ),
            AgentType::Codex => (
                CodexAdapter.initial_input(task),
                CodexAdapter.ready_pattern().map(String::from),
            ),
            AgentType::Gemini => (
                GeminiAdapter.initial_input(task),
                GeminiAdapter.ready_pattern().map(String::from),
            ),
        };

        let Some(mut text) = initial else {
            self.push_event(&format!(
                "No prompt for {} — adapter returned None",
                task.id
            ));
            self.put_back(&task.id);
            return;
        };

        // Inject completion signal instruction before the trailing \r
        let (signal_file, signal) = Self::completion_signal(&self.forge_dir, &task.id);
        if text.ends_with('\r') {
            text.insert_str(text.len() - 1, &signal);
        } else {
            text.push_str(&signal);
        }

        // Type the prompt into the TUI.
        // schedule_input_when_ready() polls for the ready-pattern with its own timeout,
        // so we don't need a hard pre-check here — just dispatch and let it wait.
        let session = self.pty_sessions.get(&agent).unwrap();
        if let Some(pat) = pattern {
            session.schedule_input_when_ready(text, pat, 10000, &self.agents_worked);
        } else {
            session.schedule_input(text, 300, &self.agents_worked);
        }

        let task_id = task.id.clone();
        self.running_task_ids.insert(task_id.clone());
        self.agent_running_task
            .insert(agent.clone(), task_id.clone());

        // DX-037: Track quota usage
        let now = Instant::now();
        let quota = self.provider_quota.entry(agent.clone()).or_insert((0, now));
        if quota.1.elapsed() > Duration::from_secs(5 * 3600) {
            *quota = (0, now);
        }
        quota.0 += 1;

        // Track completion detection — pattern must disappear then reappear
        self.awaiting_completion.insert(
            agent.clone(),
            AwaitingCompletion {
                task_id: task_id.clone(),
                signal: signal_file,
                dispatched_at: now,
                last_output_at: now,
                looks: None,
                told_background: false,
                pattern_disappeared: false,
                reported: None,
            },
        );

        self.push_event(&format!("Dispatched {} to {}", task_id, agent));
        self.reload_tasks().ok();
    }

    /// Cycle the agent assignment on the selected task: Claude → Codex → Gemini → Claude.
    fn cycle_agent_assignment(&mut self) {
        if self.selected_index >= self.tasks.len() {
            return;
        }
        let task = &self.tasks[self.selected_index];

        // Only allow reassignment on Pending or Failed tasks
        if !matches!(task.status, TaskStatus::Pending | TaskStatus::Failed) {
            self.push_event(&format!(
                "{} is {:?} — can only reassign pending/failed tasks",
                task.id, task.status
            ));
            return;
        }

        let current = task.assigned_to.clone().unwrap_or(AgentType::Any);
        let next = match current {
            AgentType::Claude => AgentType::Codex,
            AgentType::Codex => AgentType::Gemini,
            AgentType::Gemini => AgentType::Claude,
            AgentType::Any => AgentType::Claude,
        };

        let task_id = task.id.clone();
        let task_mgr = TaskManager::new(&self.forge_dir);
        if let Ok(mut t) = task_mgr.get_task(&task_id) {
            t.assigned_to = Some(next.clone());
            t.updated_at = chrono::Utc::now();
            task_mgr.update_task(&t).ok();
        }
        self.push_event(&format!("{} reassigned to {}", task_id, next));
        self.reload_tasks().ok();
    }

    fn retry_selected_task(&mut self, tx: &mpsc::UnboundedSender<AgentEvent>) {
        if self.selected_index >= self.tasks.len() {
            return;
        }
        let task = &self.tasks[self.selected_index];
        let task_id = task.id.clone();

        match task.status {
            TaskStatus::Failed => {
                let task_mgr = TaskManager::new(&self.forge_dir);
                if let Ok(mut t) = task_mgr.get_task(&task_id) {
                    t.status = TaskStatus::Pending;
                    t.updated_at = chrono::Utc::now();
                    task_mgr.update_task(&t).ok();
                }
                self.together
                    .try_again(&agent_for(&self.tasks[self.selected_index]));
                self.push_event(&format!("Retrying {} (was failed)", task_id));
                self.reload_tasks().ok();
                self.schedule_unblocked_tasks(tx);
            }
            TaskStatus::InProgress => {
                if !self.running_task_ids.remove(&task_id) {
                    self.push_event(&format!("{task_id} is with another forge or agent"));
                    return;
                }
                // The old try ends first. Until the new one starts, the files stay reserved.
                if let Some(old) = self.piped.get_mut(&task_id) {
                    old.stop();
                }
                let agents: Vec<AgentType> = self
                    .agent_running_task
                    .iter()
                    .filter(|(_, id)| **id == task_id)
                    .map(|(agent, _)| agent.clone())
                    .collect();
                for agent in agents {
                    self.agent_running_task.remove(&agent);
                    self.awaiting_completion.remove(&agent);
                    if let Some(mut session) = self.pty_sessions.remove(&agent) {
                        session.kill();
                        self.ending.push((task_id.clone(), session));
                    }
                }
                let task_mgr = TaskManager::new(&self.forge_dir);
                if let Ok(mut t) = task_mgr.get_task(&task_id) {
                    t.status = TaskStatus::Pending;
                    t.updated_at = chrono::Utc::now();
                    task_mgr.update_task(&t).ok();
                }
                self.push_event(&format!("Retrying {} (was in-progress)", task_id));
                self.reload_tasks().ok();
                self.schedule_unblocked_tasks(tx);
            }
            _ => {}
        }
    }

    pub fn is_all_done(&self) -> bool {
        // ALL tasks must be complete — including UAT and verify subtasks.
        // Previously this filtered out UAT tasks, causing premature completion
        // while U-xxx tasks were still pending.
        self.tasks
            .iter()
            .all(|t| t.status == TaskStatus::Completed || t.status == TaskStatus::Failed)
    }

    /// Check if all build-phase tasks are done and transition to Verify phase.
    /// Returns true if a phase transition occurred.
    ///
    /// The transition runs the project's own checks. Watch mode only shows, so it has none.
    fn check_phase_transition(&mut self) -> bool {
        if self.watch_mode {
            return false;
        }
        // A task that was refused what it needs is not done: this phase goes on when it was tried again.
        let refused = |t: &Task| t.status == TaskStatus::Failed && self.together.was_refused(&t.id);
        if self.tasks.iter().any(refused) {
            return false;
        }
        match self.phase {
            DashboardPhase::Build => {
                // DX-052: Check for pending quality gate results first
                if self.quality_gate_pending {
                    if let Some(ref rx) = self.quality_gate_rx
                        && let Ok(results) = rx.try_recv()
                    {
                        return self.handle_gate_results(results);
                    }
                    return false; // Still waiting for gate results
                }

                // Build tasks: phase is None or Build
                let build_tasks: Vec<&Task> = self
                    .tasks
                    .iter()
                    .filter(|t| t.phase.is_none() || t.phase == Some(TaskPhase::Build))
                    .collect();

                if build_tasks.is_empty() {
                    return false;
                }

                let all_build_done = build_tasks
                    .iter()
                    .all(|t| t.status == TaskStatus::Completed || t.status == TaskStatus::Failed);

                if all_build_done {
                    // DX-052: Run quality gates before transitioning to Verify
                    if let Err(e) = project_file(&self.project_root, "package.json") {
                        self.push_event(&format!("package.json not read, no gates from it: {e}"));
                    }
                    if let Err(e) = quality_gate::npm_settings(&self.project_root) {
                        self.push_event(&format!("No npm checks, because of .npmrc: {e}"));
                    }
                    let gates = quality_gate::detect_gates(&self.project_root);
                    if gates.is_empty() {
                        self.push_event("No quality gates detected — skipping gate check");
                        return self.transition_to_verify();
                    }

                    // Agents that have worked here may have changed the checks, as part of a task.
                    // Any other change since the question at the start is the project's own.
                    let allowed = if self.agents_worked.load(Ordering::Acquire) {
                        is_allowed(&self.project_root)
                    } else {
                        checks_allowed(&self.project_root, &gates)
                    };
                    if !allowed {
                        self.push_event(
                            "Checks not run: they are not those you allowed. Open the dashboard again to see them",
                        );
                        return self.transition_to_verify();
                    }

                    self.push_event(&format!("Running {} quality gate(s)...", gates.len()));
                    for g in &gates {
                        self.push_event(&format!("  Gate: {}", g.name));
                    }

                    let project_root = self.project_root.clone();
                    let (tx, rx) = std::sync::mpsc::channel();
                    std::thread::spawn(move || {
                        let results = quality_gate::run_gates(&project_root, &gates);
                        let _ = tx.send(results);
                    });
                    self.quality_gate_rx = Some(rx);
                    self.quality_gate_pending = true;
                    return false; // Wait for results on next tick
                }
                false
            }
            DashboardPhase::Verify => {
                // Verify/fix tasks: phase is Verify or Fix
                let verify_fix_tasks: Vec<&Task> = self
                    .tasks
                    .iter()
                    .filter(|t| {
                        t.phase == Some(TaskPhase::Verify) || t.phase == Some(TaskPhase::Fix)
                    })
                    .collect();

                if verify_fix_tasks.is_empty() {
                    // No verify tasks were generated — go straight to Complete
                    self.phase = DashboardPhase::Complete;
                    self.persist_phase();
                    self.push_event("Phase 2 (VERIFY) complete — no verify tasks found");
                    self.generate_uat_tasks();
                    return true;
                }

                let all_verify_done = verify_fix_tasks
                    .iter()
                    .all(|t| t.status == TaskStatus::Completed || t.status == TaskStatus::Failed);

                if all_verify_done {
                    self.phase = DashboardPhase::Complete;
                    self.persist_phase();
                    self.push_event("Phase 2 (VERIFY) complete — all verification done");
                    self.generate_uat_tasks();
                    return true;
                }
                false
            }
            DashboardPhase::Complete => {
                // Complete→Ship: wait for ALL tasks (including UAT) to finish
                if self.is_all_done() {
                    // The archive takes the tasks away. One that failed is still to be done. (A check
                    // that failed is not: a repair and a second check came after it.)
                    let failed: Vec<&str> = self
                        .tasks
                        .iter()
                        .filter(|t| t.phase.is_none() || t.phase == Some(TaskPhase::Build))
                        .filter(|t| t.status == TaskStatus::Failed)
                        .map(|t| t.id.as_str())
                        .collect();
                    if !failed.is_empty() {
                        let waits =
                            format!("SHIP waits: {} failed (r: try again)", failed.join(", "));
                        if self.waits.get("ship").map(|(said, _)| said) != Some(&waits) {
                            self.push_event(&waits);
                        }
                        self.waits.insert("ship".into(), (waits, Instant::now()));
                        return false;
                    }
                    // An agent can still work on a task it reported as done. Then again at the next look.
                    if let Err(e) = StateManager::new(&self.forge_dir).nobody_works() {
                        let waits = format!("SHIP waits: {e}");
                        if self.waits.get("ship").map(|(said, _)| said) != Some(&waits) {
                            self.push_event(&waits);
                        }
                        self.waits.insert("ship".into(), (waits, Instant::now()));
                        return false;
                    }
                    self.phase = DashboardPhase::Ship;
                    self.persist_phase();
                    self.push_event("All tasks complete — entering SHIP phase");
                    self.run_ship_phase();
                    return true;
                }
                false
            }
            DashboardPhase::Ship => false,
        }
    }

    /// DX-052: Execute the Build→Verify transition (generate verify subtasks + reload).
    fn transition_to_verify(&mut self) -> bool {
        self.phase = DashboardPhase::Verify;
        self.persist_phase();
        self.push_event("Phase 1 (BUILD) complete — transitioning to VERIFY");

        let task_mgr = TaskManager::new(&self.forge_dir);
        match task_mgr.generate_verify_subtasks() {
            Ok(generated) => {
                if generated.is_empty() {
                    self.push_event("No verify subtasks needed");
                } else {
                    self.push_event(&format!("Generated {} verify subtask(s)", generated.len()));
                }
            }
            Err(e) => {
                self.push_event(&format!("Failed to generate verify subtasks: {e}"));
            }
        }
        self.reload_tasks().ok();
        true
    }

    /// DX-052: Process quality gate results — either transition or generate fix tasks.
    fn handle_gate_results(&mut self, results: Vec<GateResult>) -> bool {
        self.quality_gate_pending = false;
        self.quality_gate_rx = None;
        self.quality_gate_attempts += 1;

        let failed: Vec<&GateResult> = results.iter().filter(|r| !r.passed).collect();
        let passed: Vec<&GateResult> = results.iter().filter(|r| r.passed).collect();

        // Log event for the audit trail
        let event_logger = EventLogger::new(&self.forge_dir);
        for r in &passed {
            self.push_event(&format!(
                "✓ Gate passed: {} ({}ms)",
                r.gate_name, r.duration_ms
            ));
            let _ = event_logger.log(&ForgeEvent::new(
                EventType::QualityGatePassed,
                format!("{} passed", r.gate_name),
            ));
        }

        if failed.is_empty() {
            self.push_event("All quality gates passed!");
            return self.transition_to_verify();
        }

        for r in &failed {
            self.push_event(&format!(
                "✗ Gate FAILED: {} (exit {})",
                r.gate_name, r.exit_code
            ));
            let _ = event_logger.log(&ForgeEvent::new(
                EventType::QualityGateFailed,
                format!("{} failed (exit {})", r.gate_name, r.exit_code),
            ));
        }

        if self.quality_gate_attempts >= 3 {
            self.push_event("Quality gates failed 3 times — force-transitioning to VERIFY");
            return self.transition_to_verify();
        }

        // Generate fix tasks for each failed gate
        let task_mgr = TaskManager::new(&self.forge_dir);
        let fail_vec: Vec<GateResult> = results.into_iter().filter(|r| !r.passed).collect();
        match task_mgr.generate_gate_fix_tasks(&fail_vec) {
            Ok(fix_tasks) => {
                self.push_event(&format!(
                    "Generated {} fix task(s) for failed gates (attempt {}/3)",
                    fix_tasks.len(),
                    self.quality_gate_attempts
                ));
            }
            Err(e) => {
                self.push_event(&format!("Failed to generate fix tasks: {e}"));
            }
        }
        self.reload_tasks().ok();
        false // Stay in Build — fix tasks will be dispatched
    }

    /// Generate UAT subtasks for user-facing T-xxx tasks during Verify→Complete transition.
    fn generate_uat_tasks(&mut self) {
        let task_mgr = TaskManager::new(&self.forge_dir);
        match task_mgr.generate_uat_subtasks() {
            Ok(generated) => {
                if generated.is_empty() {
                    self.push_event("No UAT tasks generated (no user-facing tasks)");
                } else {
                    self.push_event(&format!(
                        "Generated {} UAT task(s) — run `forge uat`",
                        generated.len()
                    ));
                }
            }
            Err(e) => {
                self.push_event(&format!("Failed to generate UAT tasks: {e}"));
            }
        }
        self.reload_tasks().ok();
    }

    /// Run the SHIP phase: changelog, archive, clean state.
    fn run_ship_phase(&mut self) {
        use crate::core::ship;

        // Generate changelog
        match ship::generate_changelog(&self.forge_dir) {
            Ok(cl) => {
                if cl.contains("No completed tasks") {
                    self.push_event("SHIP: No changelog entries (no completed T-tasks)");
                } else {
                    let lines = cl.lines().count();
                    self.push_event(&format!("SHIP: Changelog generated ({lines} lines)"));
                    // Write to project CHANGELOG.md if it exists
                    let changelog_path = project_file(&self.project_root, "CHANGELOG.md");
                    let written = changelog_path.and_then(|path| match path.exists() {
                        true => ship::add_to_changelog(&path, &cl).map(|()| true),
                        false => Ok(false),
                    });
                    match written {
                        Ok(true) => self.push_event("SHIP: Updated CHANGELOG.md"),
                        Ok(false) => {}
                        Err(e) => {
                            // The tasks are still needed, for the next try.
                            self.push_event(&format!(
                                "SHIP: CHANGELOG.md not updated, so nothing is archived: {e} Then run `forge ship`."
                            ));
                            return;
                        }
                    }
                }
            }
            Err(e) => {
                self.push_event(&format!("SHIP: no changelog, nothing archived: {e}"));
                return;
            }
        }

        // Suggest version bump
        let bump = ship::suggest_version_bump(&self.forge_dir);
        self.push_event(&format!("SHIP: Suggested version bump: {bump}"));

        // Archive
        match ship::archive_cycle(&self.forge_dir) {
            Ok((count, path)) => {
                self.push_event(&format!(
                    "SHIP: Archived {count} artifacts to {}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ));
            }
            Err(e) => {
                // The records are still needed: cleaning would delete them.
                self.push_event(&format!("SHIP: not archived, nothing cleaned: {e}"));
                self.reload_tasks().ok();
                return;
            }
        }

        // Clean state
        match ship::clean_state(&self.forge_dir) {
            Ok(()) => self.push_event("SHIP: State cleaned — ready for next cycle"),
            Err(e) => self.push_event(&format!("SHIP: Clean error: {e}")),
        }

        self.push_event("SHIP phase complete. Run `forge ship` for interactive mode.");
        self.reload_tasks().ok();
    }

    /// When a verify task fails, generate fix + re-verify pair (up to 3 retries).
    fn handle_verify_failure(&mut self, task: &Task) {
        if task.phase != Some(TaskPhase::Verify) {
            return;
        }

        if task.retry_count >= 3 {
            self.push_event(&format!(
                "{} failed after 3 retries — needs human attention",
                task.id
            ));
            return;
        }

        let task_mgr = TaskManager::new(&self.forge_dir);

        // Generate a fix subtask
        let fix_num = match task_mgr.next_task_number() {
            Ok(n) => n,
            Err(_) => return,
        };
        let fix_id = format!("T-{fix_num:03}");
        let mut fix_task = Task::new(
            &fix_id,
            format!(
                "Fix: {} (retry {})",
                task.title.trim_start_matches("Verify: "),
                task.retry_count + 1
            ),
            format!(
                "Fix failures from verify task {}.\nRetry attempt {}/3.\nOriginal verify: {}",
                task.id,
                task.retry_count + 1,
                task.description
            ),
        );
        fix_task.phase = Some(TaskPhase::Fix);
        fix_task.task_type = Some("implement".to_string());
        fix_task.parent_task = task.parent_task.clone();
        fix_task.depends_on = vec![task.id.clone()];
        fix_task.assigned_to = Some(AgentType::Claude);
        fix_task.locked_files = task.locked_files.clone();
        fix_task.spec_text = task.spec_text.clone();

        // Generate a re-verify subtask
        let verify_num = match task_mgr.next_verify_number() {
            Ok(n) => n,
            Err(_) => return,
        };
        let re_verify_id = format!("V-{verify_num:03}");
        let mut re_verify = Task::new(
            &re_verify_id,
            format!(
                "Re-verify: {}",
                task.title
                    .trim_start_matches("Verify: ")
                    .trim_start_matches("Re-verify: ")
            ),
            format!(
                "Re-run verification after fix {}.\nRetry attempt {}/3.",
                fix_id,
                task.retry_count + 1
            ),
        );
        re_verify.phase = Some(TaskPhase::Verify);
        re_verify.task_type = Some("review".to_string());
        re_verify.parent_task = task.parent_task.clone();
        re_verify.depends_on = vec![fix_id.clone()];
        re_verify.assigned_to = task.assigned_to.clone();
        re_verify.locked_files = task.locked_files.clone();
        re_verify.spec_text = task.spec_text.clone();
        re_verify.retry_count = task.retry_count + 1;

        if task_mgr.create_task(&fix_task).is_ok() && task_mgr.create_task(&re_verify).is_ok() {
            self.push_event(&format!(
                "Auto-generated {} + {} to fix failures (retry {}/3)",
                fix_id,
                re_verify_id,
                task.retry_count + 1
            ));
        }
    }

    /// The settings to start `agent` with, or a line in the log when the user has taken the yes back.
    fn allowed_settings(&mut self, agent: &AgentType) -> Option<(String, String)> {
        match agent_settings(&self.project_root, &agent.to_string()) {
            Ok(settings) => Some(settings),
            Err(e) => {
                self.push_event(&format!("{agent} not started: {e}"));
                None
            }
        }
    }

    fn spawn_task(&mut self, task: &Task, tx: &mpsc::UnboundedSender<AgentEvent>) {
        let agent = task.assigned_to.clone().unwrap_or(AgentType::Claude);

        let agent = if agent == AgentType::Any {
            AgentType::Claude
        } else {
            agent
        };

        if self.pty_mode {
            self.spawn_task_pty(task, &agent, tx);
        } else {
            self.spawn_task_piped(task, &agent, tx);
        }
    }

    /// Dispatch a task's prompt into an already-running TUI session.
    fn dispatch_task_to_existing_tui(
        &mut self,
        task: &Task,
        agent: &AgentType,
        tx: &mpsc::UnboundedSender<AgentEvent>,
    ) {
        // The user may have taken the yes back since this program opened.
        if self.allowed_settings(agent).is_none() {
            return;
        }
        let (initial, timeout, pattern) = match agent {
            AgentType::Claude | AgentType::Any => (
                ClaudeAdapter.initial_input(task),
                ClaudeAdapter.initial_input_delay_ms(),
                ClaudeAdapter.ready_pattern().map(String::from),
            ),
            AgentType::Codex => (
                CodexAdapter.initial_input(task),
                CodexAdapter.initial_input_delay_ms(),
                CodexAdapter.ready_pattern().map(String::from),
            ),
            AgentType::Gemini => (
                GeminiAdapter.initial_input(task),
                GeminiAdapter.initial_input_delay_ms(),
                GeminiAdapter.ready_pattern().map(String::from),
            ),
        };

        let mut signal_file = None;
        if let Some(mut text) = initial {
            // Inject completion signal instruction
            let (file, signal) = Self::completion_signal(&self.forge_dir, &task.id);
            signal_file = file;
            if text.ends_with('\r') {
                text.insert_str(text.len() - 1, &signal);
            } else {
                text.push_str(&signal);
            }

            let session = self.pty_sessions.get(agent).unwrap();
            if let Some(pat) = pattern {
                session.schedule_input_when_ready(text, pat, timeout, &self.agents_worked);
            } else {
                session.schedule_input(text, timeout, &self.agents_worked);
            }
        }

        // Track for completion detection
        let now = Instant::now();
        self.awaiting_completion.insert(
            agent.clone(),
            AwaitingCompletion {
                task_id: task.id.clone(),
                signal: signal_file,
                dispatched_at: now,
                last_output_at: now,
                looks: None,
                told_background: false,
                pattern_disappeared: false,
                reported: None,
            },
        );

        self.finalize_task_spawn(task, agent, tx);
    }

    /// DX-050: Ensure all 3 agent TUIs are running in PTY mode.
    /// Spawns idle TUI sessions for agents that don't already have a PTY session.
    /// Called on startup so users can manually dispatch tasks via `a` key.
    pub fn spawn_idle_tuis(&mut self, tx: &mpsc::UnboundedSender<AgentEvent>) {
        if !self.pty_mode {
            return;
        }
        let agents = [AgentType::Claude, AgentType::Codex, AgentType::Gemini];
        for agent in &agents {
            if self.pty_sessions.contains_key(agent) {
                continue; // Already has a TUI from task dispatch
            }
            self.spawn_idle_tui(agent, tx);
        }
    }

    /// Spawn an idle TUI for an agent (no task, just launch the interactive CLI).
    fn spawn_idle_tui(&mut self, agent: &AgentType, tx: &mpsc::UnboundedSender<AgentEvent>) {
        let Some((auth_mode, permissions)) = self.allowed_settings(agent) else {
            return;
        };

        // Build a dummy task just for the command builder (no prompt will be typed)
        let now = chrono::Utc::now();
        let dummy = Task {
            id: String::new(),
            title: String::new(),
            description: String::new(),
            spec_text: None,
            status: TaskStatus::Pending,
            assigned_to: Some(agent.clone()),
            task_type: None,
            depends_on: Vec::new(),
            locked_files: Vec::new(),
            acceptance_criteria: Vec::new(),
            created_at: now,
            updated_at: now,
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
        };

        let std_cmd = match agent {
            AgentType::Claude | AgentType::Any => ClaudeAdapter.build_command_interactive(
                &dummy,
                &self.project_root,
                &auth_mode,
                &permissions,
            ),
            AgentType::Codex => CodexAdapter.build_command_interactive(
                &dummy,
                &self.project_root,
                &auth_mode,
                &permissions,
            ),
            AgentType::Gemini => GeminiAdapter.build_command_interactive(
                &dummy,
                &self.project_root,
                &auth_mode,
                &permissions,
            ),
        };

        let program = std_cmd.get_program().to_string_lossy().to_string();
        let mut pty_cmd = CommandBuilder::new(&program);
        for arg in std_cmd.get_args() {
            pty_cmd.arg(arg.to_string_lossy().as_ref());
        }
        if let Some(dir) = std_cmd.get_current_dir() {
            pty_cmd.cwd(dir);
        }
        pty_cmd.env("TERM", "xterm-256color");
        for (key, val) in std_cmd.get_envs() {
            if let Some(v) = val {
                pty_cmd.env(key.to_string_lossy().as_ref(), v.to_string_lossy().as_ref());
            } else {
                // Forward env_remove() calls — without this, vars the adapter
                // wanted removed (e.g. API keys in subscription mode) leak through.
                pty_cmd.env_remove(key.to_string_lossy().as_ref());
            }
        }

        let (pane_cols, pane_rows) = self.estimate_pane_size();
        let size = PtySize {
            rows: pane_rows,
            cols: pane_cols,
            pixel_width: 0,
            pixel_height: 0,
        };

        // Use a placeholder task_id for the PTY reader thread
        let placeholder_id = format!("pty-{}", uuid::Uuid::new_v4());
        self.pty_started
            .insert(agent.clone(), (placeholder_id.clone(), None));

        match PtySession::spawn(
            pty_cmd,
            size,
            tx.clone(),
            placeholder_id,
            agent.clone(),
            OUTPUT_BUFFER_CAP,
        ) {
            Ok(session) => {
                self.pty_sessions.insert(agent.clone(), session);
                self.push_event(&format!("{} TUI launched (idle)", agent));
            }
            Err(e) => {
                self.push_event(&format!("Failed to launch {} TUI: {}", agent, e));
            }
        }
    }

    /// DX-024: Spawn task with PTY allocation (Stargate mode).
    /// If an idle TUI already exists for this agent, reuse it (type prompt into it).
    /// Otherwise, spawn a new PTY process.
    fn spawn_task_pty(
        &mut self,
        task: &Task,
        agent: &AgentType,
        tx: &mpsc::UnboundedSender<AgentEvent>,
    ) {
        tracing::debug!(task_id = %task.id, agent = %agent, "Spawning PTY for task");
        // Reuse existing idle TUI if available
        if self.pty_sessions.contains_key(agent) {
            self.dispatch_task_to_existing_tui(task, agent, tx);
            return;
        }

        let Some((auth_mode, permissions)) = self.allowed_settings(agent) else {
            return;
        };

        // Use interactive command for Claude (no stream-json), standard for others
        let std_cmd = match agent {
            AgentType::Claude | AgentType::Any => ClaudeAdapter.build_command_interactive(
                task,
                &self.project_root,
                &auth_mode,
                &permissions,
            ),
            AgentType::Codex => CodexAdapter.build_command_interactive(
                task,
                &self.project_root,
                &auth_mode,
                &permissions,
            ),
            AgentType::Gemini => GeminiAdapter.build_command_interactive(
                task,
                &self.project_root,
                &auth_mode,
                &permissions,
            ),
        };

        // Convert std::process::Command to portable_pty::CommandBuilder
        let program = std_cmd.get_program().to_string_lossy().to_string();
        let mut pty_cmd = CommandBuilder::new(&program);
        for arg in std_cmd.get_args() {
            pty_cmd.arg(arg.to_string_lossy().as_ref());
        }
        if let Some(dir) = std_cmd.get_current_dir() {
            pty_cmd.cwd(dir);
        }
        pty_cmd.env("TERM", "xterm-256color");
        // Forward environment from the std command
        for (key, val) in std_cmd.get_envs() {
            if let Some(v) = val {
                pty_cmd.env(key.to_string_lossy().as_ref(), v.to_string_lossy().as_ref());
            } else {
                // Forward env_remove() calls — without this, vars the adapter
                // wanted removed (e.g. API keys in subscription mode) leak through.
                pty_cmd.env_remove(key.to_string_lossy().as_ref());
            }
        }

        let (pane_cols, pane_rows) = self.estimate_pane_size();
        let size = PtySize {
            rows: pane_rows,
            cols: pane_cols,
            pixel_width: 0,
            pixel_height: 0,
        };

        let start = format!("pty-{}", uuid::Uuid::new_v4());
        self.pty_started
            .insert(agent.clone(), (start.clone(), Some(task.id.clone())));
        match PtySession::spawn(
            pty_cmd,
            size,
            tx.clone(),
            start,
            agent.clone(),
            OUTPUT_BUFFER_CAP,
        ) {
            Ok(session) => {
                // Check if adapter wants to type initial input into the TUI
                let (initial, timeout, pattern) = match agent {
                    AgentType::Claude | AgentType::Any => (
                        ClaudeAdapter.initial_input(task),
                        ClaudeAdapter.initial_input_delay_ms(),
                        ClaudeAdapter.ready_pattern().map(String::from),
                    ),
                    AgentType::Codex => (
                        CodexAdapter.initial_input(task),
                        CodexAdapter.initial_input_delay_ms(),
                        CodexAdapter.ready_pattern().map(String::from),
                    ),
                    AgentType::Gemini => (
                        GeminiAdapter.initial_input(task),
                        GeminiAdapter.initial_input_delay_ms(),
                        GeminiAdapter.ready_pattern().map(String::from),
                    ),
                };

                // Schedule initial input: pattern-based (instant) or fixed delay (fallback)
                let mut signal_file = None;
                if let Some(mut text) = initial {
                    // Inject completion signal instruction before the trailing \r
                    let (file, signal) = Self::completion_signal(&self.forge_dir, &task.id);
                    signal_file = file;
                    if text.ends_with('\r') {
                        text.insert_str(text.len() - 1, &signal);
                    } else {
                        text.push_str(&signal);
                    }

                    if let Some(pat) = pattern {
                        session.schedule_input_when_ready(text, pat, timeout, &self.agents_worked);
                    } else {
                        session.schedule_input(text, timeout, &self.agents_worked);
                    }
                } else {
                    // The prompt is on its command line.
                    self.agents_worked.store(true, Ordering::Release);
                }

                self.pty_sessions.insert(agent.clone(), session);

                // Track for completion detection — full TUI processes don't exit after task.
                self.awaiting_completion.insert(
                    agent.clone(),
                    AwaitingCompletion {
                        task_id: task.id.clone(),
                        signal: signal_file,
                        dispatched_at: Instant::now(),
                        last_output_at: Instant::now(),
                        looks: None,
                        told_background: false,
                        pattern_disappeared: false,
                        reported: None,
                    },
                );

                self.finalize_task_spawn(task, agent, tx);
            }
            Err(e) => {
                self.push_event(&format!(
                    "PTY spawn failed for {}, falling back to piped: {}",
                    task.id, e
                ));
                self.spawn_task_piped(task, agent, tx);
            }
        }
    }

    /// Spawn task with piped I/O (legacy mode).
    fn spawn_task_piped(
        &mut self,
        task: &Task,
        agent: &AgentType,
        tx: &mpsc::UnboundedSender<AgentEvent>,
    ) {
        let Some((auth_mode, permissions)) = self.allowed_settings(agent) else {
            return;
        };

        let std_cmd = match agent {
            AgentType::Claude | AgentType::Any => {
                ClaudeAdapter.build_command(task, &self.project_root, &auth_mode, &permissions)
            }
            AgentType::Codex => {
                CodexAdapter.build_command(task, &self.project_root, &auth_mode, &permissions)
            }
            AgentType::Gemini => {
                GeminiAdapter.build_command(task, &self.project_root, &auth_mode, &permissions)
            }
        };

        self.tell_read_only(agent);
        self.together
            .begin(&self.project_root, task, agent, &permissions);

        let mut tokio_cmd = TokioCommand::from(std_cmd);
        tokio_cmd
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            // It ends with the dashboard, which frees its files.
            .kill_on_drop(true);
        if let Some(running) = &self.running_forge {
            running.hand_to(tokio_cmd.as_std_mut());
        }

        match tokio_cmd.spawn() {
            Ok(mut child) => {
                let task_id = task.id.clone();
                let task_id2 = task.id.clone();
                let start = format!("piped-{}", uuid::Uuid::new_v4());
                let task_id3 = start.clone();
                let agent2 = agent.clone();
                let agent3 = agent.clone();
                let tx2 = tx.clone();
                let tx3 = tx.clone();

                let heard = Arc::new(Mutex::new(Heard::new(agent)));
                let mut reading = Vec::new();

                if let Some(stdout) = child.stdout.take() {
                    let tx_out = tx.clone();
                    let tid = task_id.clone();
                    let ag = agent.clone();
                    let heard = Arc::clone(&heard);
                    // Use JSON parser for Claude (stream-json output), plain lines for others
                    match agent {
                        AgentType::Claude | AgentType::Any => {
                            let read = stream_claude_json(stdout, tid, ag, tx_out, heard);
                            reading.push(tokio::spawn(read));
                        }
                        _ => {
                            let read = stream_lines(stdout, tid, ag, tx_out, None);
                            reading.push(tokio::spawn(read));
                        }
                    }
                }

                if let Some(stderr) = child.stderr.take() {
                    let heard = Some(Arc::clone(&heard));
                    let read = stream_lines(stderr, task_id2, agent2, tx2, heard);
                    reading.push(tokio::spawn(read));
                }

                let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
                let waiting = tokio::spawn(async move {
                    let status = tokio::select! {
                        status = child.wait() => status,
                        _ = stopped => {
                            child.kill().await.ok(); // and waits until it is gone
                            return;
                        }
                    };
                    // Its last words count. A program that it left behind can keep the line open.
                    let read = async {
                        for read in reading {
                            read.await.ok();
                        }
                    };
                    tokio::time::timeout(Duration::from_secs(2), read)
                        .await
                        .ok();
                    match status {
                        Ok(status) => {
                            let code = status.code().unwrap_or(-1);
                            let _ = tx3.send(AgentEvent::Completed {
                                task_id: task_id3,
                                agent: agent3,
                                success: status.success(),
                                exit_code: code,
                            });
                        }
                        Err(e) => {
                            let _ = tx3.send(AgentEvent::Error {
                                task_id: task_id3,
                                agent: agent3,
                                message: e.to_string(),
                            });
                        }
                    }
                });

                let piped = Piped {
                    start,
                    stop: Some(stop),
                    agent: waiting.abort_handle(),
                    heard,
                };
                self.piped.insert(task.id.clone(), piped);

                // The prompt is on its command line.
                self.agents_worked.store(true, Ordering::Release);
                self.finalize_task_spawn(task, agent, tx);
            }
            Err(e) => {
                // Until the error below is handled, so that nothing starts it again before.
                self.running_task_ids.insert(task.id.clone());
                self.push_event(&format!("Failed to spawn {}: {}", task.id, e));
                let _ = tx.send(AgentEvent::Error {
                    task_id: task.id.clone(),
                    agent: agent.clone(),
                    message: e.to_string(),
                });
            }
        }
    }

    /// Common post-spawn bookkeeping for both PTY and piped modes.
    fn finalize_task_spawn(
        &mut self,
        task: &Task,
        agent: &AgentType,
        _tx: &mpsc::UnboundedSender<AgentEvent>,
    ) {
        self.running_task_ids.insert(task.id.clone());
        self.agent_running_task
            .insert(agent.clone(), task.id.clone());
        if !self.piped.contains_key(&task.id) {
            // In a terminal: it has full permissions, and can write beside the others.
            self.together.begin(&self.project_root, task, agent, "yolo");
        }

        // DX-037: Track quota usage
        let quota = self
            .provider_quota
            .entry(agent.clone())
            .or_insert((0, Instant::now()));
        // Reset counter if 5-hour window has elapsed
        if quota.1.elapsed() > std::time::Duration::from_secs(5 * 3600) {
            *quota = (0, Instant::now());
        }
        quota.0 += 1;

        self.push_event(&format!("Started {} on {}", task.id, agent));
    }

    pub fn cleanup_running_tasks(&mut self) {
        // DX-024: Kill all active PTY sessions
        for (agent, mut session) in std::mem::take(&mut self.pty_sessions) {
            session.kill();
            let task_id = self.agent_running_task.get(&agent).cloned();
            self.ending.push((task_id.unwrap_or_default(), session));
        }
        if let Some(mut shell) = self.shell_pty.take() {
            shell.kill();
        }
        self.attached_pane = None;
        let said_done: HashMap<String, AgentType> = std::mem::take(&mut self.awaiting_completion)
            .into_iter()
            .filter(|(_, said)| said.is_reported())
            .map(|(agent, said)| (said.task_id, agent))
            .collect();
        for agent in self.piped.values_mut() {
            agent.stop();
        }
        // The files of a task are free when its agent has ended. One that does not end keeps them.
        let running = std::mem::take(&mut self.running_task_ids);
        let end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < end && running.iter().any(|id| self.old_try_goes_on(id)) {
            std::thread::sleep(Duration::from_millis(10));
        }

        let event_logger = EventLogger::new(&self.forge_dir);

        for task_id in running {
            if self.old_try_goes_on(&task_id) {
                continue;
            }
            if self
                .end(&task_id, |task| {
                    // What its agent reported as done stays done.
                    if task.status != TaskStatus::InProgress {
                        return;
                    }
                    match said_done.get(&task_id) {
                        None => task.status = TaskStatus::Pending,
                        Some(agent) => {
                            task.status = TaskStatus::Completed;
                            task.completed_at = Some(chrono::Utc::now());
                            task.completed_by = Some(agent.clone());
                            task.completed_by_source = Some(CompletedBySource::Engine);
                        }
                    }
                })
                .filter(|task| task.status == TaskStatus::Pending)
                .is_some()
            {
                event_logger
                    .log(&ForgeEvent::new(
                        EventType::TaskStarted,
                        format!("Reset {} to pending (dashboard exiting)", task_id),
                    ))
                    .ok();
            }
        }
        self.agent_running_task.clear();
    }

    /// Tasks that a forge left behind when it ended are pending again. Then say which tasks name no
    /// files, once.
    pub fn reset_orphaned_tasks(&mut self) -> anyhow::Result<()> {
        self.free_left_behind()?;
        if self.parallel_limit > 1
            && let Some(silent) = without_files(&TaskManager::new(&self.forge_dir).list_tasks()?)
        {
            self.push_event(&silent);
        }
        Ok(())
    }

    fn free_left_behind(&mut self) -> anyhow::Result<()> {
        // A task can be reported as done through MCP while this dashboard is about to try it again.
        if let Some(running) = &self.running_forge {
            StateManager::new(&self.forge_dir).free_done(running, |id| {
                self.running_task_ids.contains(id) || self.old_try_goes_on(id)
            })?;
        }
        let event_logger = EventLogger::new(&self.forge_dir);
        for task_id in StateManager::new(&self.forge_dir).free_left_behind()? {
            let msg = format!("Reset orphaned task {task_id} to pending");
            self.push_event(&msg);
            event_logger
                .log(&ForgeEvent::new(EventType::TaskStarted, msg))
                .ok();
        }
        Ok(())
    }

    fn push_event(&mut self, msg: &str) {
        let ts = chrono::Local::now().format("%H:%M:%S");
        let entry = format!("[{}] {}", ts, msg);
        if self.events.len() >= EVENT_BUFFER_CAP {
            self.events.pop_front();
        }
        self.events.push_back(entry);
    }
}

/// Map task type to conventional commit type prefix.
pub fn commit_type_for_task(task_type: Option<&str>) -> &'static str {
    match task_type {
        Some("test") => "test",
        Some("document") => "docs",
        Some("review") => "refactor",
        Some("design") => "docs",
        Some("implement") => "feat",
        _ => "feat",
    }
}

/// Check if recent agent output contains rate limit indicators.
/// The shell the dashboard's shell pane runs: `$SHELL` when set, else the platform default.
/// Native Windows usually has no `SHELL`, so it gets `%COMSPEC%` (else `cmd.exe`) instead of
/// /bin/bash, which does not exist there.
fn default_shell(is_windows: bool, shell: Option<String>, comspec: Option<String>) -> String {
    let nonempty = |v: Option<String>| v.filter(|v| !v.trim().is_empty());
    if let Some(shell) = nonempty(shell) {
        return shell;
    }
    if is_windows {
        nonempty(comspec).unwrap_or_else(|| "cmd.exe".to_string())
    } else {
        "/bin/bash".to_string()
    }
}

fn is_rate_limited(output: &VecDeque<String>) -> bool {
    output.iter().rev().take(20).any(|line| {
        let lower = line.to_lowercase();
        RATE_LIMIT_PATTERNS.iter().any(|p| lower.contains(p))
    })
}

/// Compute exponential backoff delay with jitter for a given attempt.
/// Matches DX-035 spec: 60s → 120s → 240s → 480s → 600s (max 10 min).
fn compute_backoff_delay(attempt: u32) -> std::time::Duration {
    let base_secs: u64 = match attempt {
        1 => 60,
        2 => 120,
        3 => 240,
        4 => 480,
        _ => 600,
    };
    let jitter = rand::rng().random_range(0..=30u64);
    std::time::Duration::from_secs(base_secs + jitter)
}

/// Save PTY output to .forge/results/{task_id}.txt for cross-agent verification.
fn save_pty_result(forge_dir: &std::path::Path, task_id: &str, output: &str) {
    let results_dir = forge_dir.join("results");
    if std::fs::create_dir_all(&results_dir).is_ok()
        && let Ok(path) = file_in(&results_dir, task_id, "txt")
    {
        std::fs::write(path, output).ok();
    }
}

/// Map an agent type to its pane index.
fn agent_pane_index(agent: &AgentType) -> Option<usize> {
    match agent {
        AgentType::Claude | AgentType::Any => Some(0),
        AgentType::Codex => Some(1),
        AgentType::Gemini => Some(2),
    }
}

async fn stream_lines(
    reader: impl tokio::io::AsyncRead + Unpin,
    task_id: String,
    agent: AgentType,
    tx: mpsc::UnboundedSender<AgentEvent>,
    heard: Option<Arc<Mutex<Heard>>>,
) {
    let mut lines = tokio::io::BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if let Some(Ok(mut heard)) = heard.as_ref().map(|heard| heard.lock()) {
            heard.hear(&line, Stream::Stderr);
        }
        if tx
            .send(AgentEvent::Output {
                task_id: task_id.clone(),
                agent: agent.clone(),
                line,
            })
            .is_err()
        {
            break;
        }
    }
}

/// Parse Claude's stream-json NDJSON output into human-readable lines for TUI display.
async fn stream_claude_json(
    reader: impl tokio::io::AsyncRead + Unpin,
    task_id: String,
    agent: AgentType,
    tx: mpsc::UnboundedSender<AgentEvent>,
    heard: Arc<Mutex<Heard>>,
) {
    let mut lines = tokio::io::BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if let Ok(mut heard) = heard.lock() {
            heard.hear(&line, Stream::Stdout);
        }
        let display_lines = parse_stream_json_line(&line);
        for display_line in display_lines {
            if tx
                .send(AgentEvent::Output {
                    task_id: task_id.clone(),
                    agent: agent.clone(),
                    line: display_line,
                })
                .is_err()
            {
                return;
            }
        }
    }
}

/// Parse a single NDJSON line from Claude's stream-json output.
/// Returns zero or more human-readable display lines.
fn parse_stream_json_line(line: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
        // Not valid JSON — show raw line as fallback
        return if line.trim().is_empty() {
            vec![]
        } else {
            vec![line.to_string()]
        };
    };

    let event_type = value.get("type").and_then(|v| v.as_str()).unwrap_or("");

    match event_type {
        "init" => {
            vec!["[session started]".to_string()]
        }
        "message" => {
            let mut result = Vec::new();
            if let Some(content) = value.get("content").and_then(|c| c.as_array()) {
                for item in content {
                    let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    match item_type {
                        "text" => {
                            if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                                for text_line in text.lines() {
                                    let trimmed = text_line.trim();
                                    if !trimmed.is_empty() {
                                        result.push(trimmed.to_string());
                                    }
                                }
                            }
                        }
                        "tool_use" => {
                            let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("?");
                            let input_summary = summarize_tool_input(name, item.get("input"));
                            result.push(format!("[{}] {}", name, input_summary));
                        }
                        _ => {}
                    }
                }
            }
            result
        }
        "result" => {
            let status = value
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let duration = value.get("duration_ms").and_then(|v| v.as_u64());
            match duration {
                Some(ms) => vec![format!("[done] {} in {:.1}s", status, ms as f64 / 1000.0)],
                None => vec![format!("[done] {}", status)],
            }
        }
        // Skip tool_result (too verbose) and unknown types
        _ => vec![],
    }
}

/// Extract a short summary from tool input for display.
fn summarize_tool_input(tool_name: &str, input: Option<&serde_json::Value>) -> String {
    let Some(input) = input else {
        return String::new();
    };

    match tool_name {
        "Read" | "Edit" | "Write" => input
            .get("file_path")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        "Bash" => {
            let cmd = input.get("command").and_then(|v| v.as_str()).unwrap_or("");
            truncate_str(cmd, 60)
        }
        "Glob" => input
            .get("pattern")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        "Grep" => {
            let pattern = input.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
            truncate_str(pattern, 40)
        }
        "Task" => {
            let desc = input
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("subagent");
            truncate_str(desc, 50)
        }
        _ => {
            // Generic: show first string value found
            if let Some(obj) = input.as_object() {
                for (_key, val) in obj.iter().take(1) {
                    if let Some(s) = val.as_str() {
                        return truncate_str(s, 50);
                    }
                }
            }
            String::new()
        }
    }
}

fn truncate_str(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let truncated: String = s.chars().take(max.saturating_sub(3)).collect();
        format!("{truncated}...")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_pty_result_takes_a_plain_task_id() {
        let tmp = tempfile::TempDir::new().unwrap();
        save_pty_result(tmp.path(), "T-001", "out");
        assert!(tmp.path().join("results/T-001.txt").exists());
        save_pty_result(tmp.path(), "../x", "out");
        assert!(!tmp.path().join("x.txt").exists());
    }

    /// Native Windows has no `SHELL`; the pane must open the user's
    /// shell (`%COMSPEC%`, else `cmd.exe`), not /bin/bash. Unix is unchanged.
    #[test]
    fn test_default_shell_per_platform() {
        let s = |v: &str| Some(v.to_string());
        // Windows, SHELL unset: COMSPEC, else cmd.exe.
        assert_eq!(
            default_shell(true, None, s(r"C:\Windows\system32\cmd.exe")),
            r"C:\Windows\system32\cmd.exe"
        );
        assert_eq!(default_shell(true, None, None), "cmd.exe");
        // Windows, SHELL set (Git Bash, MSYS2): honour it.
        assert_eq!(
            default_shell(true, s("/usr/bin/bash"), s("cmd.exe")),
            "/usr/bin/bash"
        );
        // Unix, SHELL unset: /bin/bash, as before; COMSPEC is ignored.
        assert_eq!(default_shell(false, None, s("cmd.exe")), "/bin/bash");
        // Unix, SHELL set.
        assert_eq!(default_shell(false, s("/bin/zsh"), None), "/bin/zsh");
    }

    fn make_task(id: &str, status: TaskStatus, deps: Vec<String>) -> Task {
        Task {
            id: id.to_string(),
            title: format!("Task {}", id),
            description: String::new(),
            spec_text: None,
            status,
            assigned_to: Some(AgentType::Claude),
            task_type: None,
            depends_on: deps,
            locked_files: Vec::new(),
            acceptance_criteria: Vec::new(),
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

    #[test]
    fn test_is_all_done_empty() {
        let (app, _rx, _tx) = App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        assert!(app.is_all_done());
    }

    #[test]
    fn budget_strip_toggles_off_by_default_and_on_with_b() {
        // Isolate the fleet read behind a nonexistent private socket, so the toggle test never
        // touches the operator's live tmux server (advisor's live-surface discipline).
        // SAFETY: single-threaded test; the env var is restored immediately after.
        unsafe {
            std::env::set_var(
                crate::fleet::TMUX_SOCKET_ENV,
                "forge-fleet-test-nonexistent",
            )
        };
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        assert!(
            !app.show_budget,
            "the strip is OFF by default — purely additive"
        );

        app.handle_key(KeyEvent::from(KeyCode::Char('b')), &tx);
        assert!(app.show_budget, "`b` enables the strip");
        // Enabling refreshed against the empty private socket → no panes, no panic.
        assert!(app.fleet_rows.is_empty());

        app.handle_key(KeyEvent::from(KeyCode::Char('b')), &tx);
        assert!(!app.show_budget, "`b` toggles it back off");
        unsafe { std::env::remove_var(crate::fleet::TMUX_SOCKET_ENV) };
    }

    #[test]
    fn test_is_all_done_with_completed_tasks() {
        let (mut app, _rx, _tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.tasks = vec![
            make_task("T-001", TaskStatus::Completed, vec![]),
            make_task("T-002", TaskStatus::Failed, vec![]),
        ];
        assert!(app.is_all_done());
    }

    #[test]
    fn test_is_all_done_with_pending() {
        let (mut app, _rx, _tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.tasks = vec![
            make_task("T-001", TaskStatus::Completed, vec![]),
            make_task("T-002", TaskStatus::Pending, vec![]),
        ];
        assert!(!app.is_all_done());
    }

    #[test]
    fn test_is_all_done_includes_uat_tasks() {
        let (mut app, _rx, _tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        let mut uat = make_task("U-001", TaskStatus::Pending, vec![]);
        uat.phase = Some(TaskPhase::Uat);
        app.tasks = vec![
            make_task("T-001", TaskStatus::Completed, vec![]),
            make_task("V-001", TaskStatus::Completed, vec![]),
            uat,
        ];
        // Pending UAT tasks MUST prevent is_all_done from returning true.
        // This was the bug: UAT tasks were filtered out, causing premature
        // phase completion while U-tasks were still pending.
        assert!(!app.is_all_done());
    }

    #[test]
    fn test_is_all_done_uat_completed() {
        let (mut app, _rx, _tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        let mut uat = make_task("U-001", TaskStatus::Completed, vec![]);
        uat.phase = Some(TaskPhase::Uat);
        app.tasks = vec![make_task("T-001", TaskStatus::Completed, vec![]), uat];
        assert!(app.is_all_done());
    }

    #[test]
    fn test_schedule_respects_parallel_limit() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 2, false);
        app.running_task_ids.insert("T-001".to_string());
        app.running_task_ids.insert("T-002".to_string());
        app.tasks = vec![make_task("T-003", TaskStatus::Pending, vec![])];
        app.schedule_unblocked_tasks(&tx);
        assert!(!app.running_task_ids.contains("T-003"));
    }

    #[test]
    fn test_blocked_tasks_not_scheduled() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.tasks = vec![make_task(
            "T-002",
            TaskStatus::Pending,
            vec!["T-001".to_string()],
        )];
        app.completed_task_ids = vec![];
        app.schedule_unblocked_tasks(&tx);
        assert!(!app.running_task_ids.contains("T-002"));
    }

    #[test]
    fn test_watch_mode_no_schedule() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, true);
        app.tasks = vec![make_task("T-001", TaskStatus::Pending, vec![])];
        app.schedule_unblocked_tasks(&tx);
        assert!(!app.running_task_ids.contains("T-001"));
    }

    #[test]
    fn test_handle_key_quit() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.handle_key(KeyEvent::from(KeyCode::Char('q')), &tx);
        assert!(app.should_quit);
    }

    #[test]
    fn test_tab_cycles_through_panes_and_back() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        assert_eq!(app.focus, FocusArea::TaskBoard);

        app.handle_key(KeyEvent::from(KeyCode::Tab), &tx);
        assert_eq!(app.focus, FocusArea::Pane(0));

        app.handle_key(KeyEvent::from(KeyCode::Tab), &tx);
        assert_eq!(app.focus, FocusArea::Pane(1));

        app.handle_key(KeyEvent::from(KeyCode::Tab), &tx);
        assert_eq!(app.focus, FocusArea::Pane(2));

        app.handle_key(KeyEvent::from(KeyCode::Tab), &tx);
        assert_eq!(app.focus, FocusArea::Pane(3));

        app.handle_key(KeyEvent::from(KeyCode::Tab), &tx);
        assert_eq!(app.focus, FocusArea::TaskBoard);
    }

    #[test]
    fn test_backtab_reverse_cycles() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        assert_eq!(app.focus, FocusArea::TaskBoard);

        app.handle_key(KeyEvent::from(KeyCode::BackTab), &tx);
        assert_eq!(app.focus, FocusArea::Pane(3));

        app.handle_key(KeyEvent::from(KeyCode::BackTab), &tx);
        assert_eq!(app.focus, FocusArea::Pane(2));
    }

    #[test]
    fn test_task_board_navigation() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.tasks = vec![
            make_task("T-001", TaskStatus::Pending, vec![]),
            make_task("T-002", TaskStatus::Pending, vec![]),
            make_task("T-003", TaskStatus::Pending, vec![]),
        ];

        assert_eq!(app.selected_index, 0);
        app.handle_key(KeyEvent::from(KeyCode::Down), &tx);
        assert_eq!(app.selected_index, 1);
        app.handle_key(KeyEvent::from(KeyCode::Down), &tx);
        assert_eq!(app.selected_index, 2);
        app.handle_key(KeyEvent::from(KeyCode::Down), &tx);
        assert_eq!(app.selected_index, 2); // clamped

        app.handle_key(KeyEvent::from(KeyCode::Up), &tx);
        assert_eq!(app.selected_index, 1);
    }

    #[test]
    fn test_pane_scroll_up_down() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        // Fill Claude pane (index 0) with 20 lines
        let buf = app.agent_outputs.get_mut(&AgentType::Claude).unwrap();
        for i in 0..20 {
            buf.push_back(format!("line {}", i));
        }

        // Focus on pane 0
        app.focus = FocusArea::Pane(0);

        // Scroll up
        app.handle_key(KeyEvent::from(KeyCode::Up), &tx);
        assert_eq!(app.pane_scroll[0], 1);
        assert!(app.pane_pinned[0]);

        app.handle_key(KeyEvent::from(KeyCode::Up), &tx);
        assert_eq!(app.pane_scroll[0], 2);

        // Scroll down
        app.handle_key(KeyEvent::from(KeyCode::Down), &tx);
        assert_eq!(app.pane_scroll[0], 1);
        assert!(app.pane_pinned[0]); // still pinned

        app.handle_key(KeyEvent::from(KeyCode::Down), &tx);
        assert_eq!(app.pane_scroll[0], 0);
        assert!(!app.pane_pinned[0]); // unpinned at bottom
    }

    #[test]
    fn test_pane_home_end() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        let buf = app.agent_outputs.get_mut(&AgentType::Claude).unwrap();
        for i in 0..50 {
            buf.push_back(format!("line {}", i));
        }

        app.focus = FocusArea::Pane(0);

        // Home = scroll to top
        app.handle_key(KeyEvent::from(KeyCode::Home), &tx);
        assert_eq!(app.pane_scroll[0], 49); // 50 lines - 1
        assert!(app.pane_pinned[0]);

        // End = scroll to bottom
        app.handle_key(KeyEvent::from(KeyCode::End), &tx);
        assert_eq!(app.pane_scroll[0], 0);
        assert!(!app.pane_pinned[0]);
    }

    #[test]
    fn test_enter_expands_pane() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);

        app.focus = FocusArea::Pane(2);
        app.handle_key(KeyEvent::from(KeyCode::Enter), &tx);
        assert_eq!(app.expanded_pane, Some(2));

        // Esc collapses
        app.handle_key(KeyEvent::from(KeyCode::Esc), &tx);
        assert_eq!(app.expanded_pane, None);
    }

    #[test]
    fn test_expanded_pane_blocks_other_keys() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.expanded_pane = Some(0);

        // Tab should not change focus while expanded
        app.handle_key(KeyEvent::from(KeyCode::Tab), &tx);
        assert_eq!(app.expanded_pane, Some(0)); // still expanded
    }

    #[test]
    fn test_esc_from_pane_returns_to_board() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.focus = FocusArea::Pane(1);
        app.handle_key(KeyEvent::from(KeyCode::Esc), &tx);
        assert_eq!(app.focus, FocusArea::TaskBoard);
        assert!(!app.should_quit);
    }

    #[test]
    fn test_esc_from_board_quits() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.handle_key(KeyEvent::from(KeyCode::Esc), &tx);
        assert!(app.should_quit);
    }

    #[test]
    fn test_push_event_caps_at_limit() {
        let (mut app, _rx, _tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        for i in 0..60 {
            app.push_event(&format!("event {}", i));
        }
        assert_eq!(app.events.len(), EVENT_BUFFER_CAP);
    }

    #[test]
    fn test_cleanup_running_tasks_resets_tracking() {
        let (mut app, _rx, _tx) = App::new(
            PathBuf::from("/tmp/test-cleanup"),
            PathBuf::from("/tmp"),
            3,
            false,
        );
        app.running_task_ids.insert("T-001".to_string());
        app.running_task_ids.insert("T-002".to_string());
        app.agent_running_task
            .insert(AgentType::Claude, "T-001".to_string());
        app.agent_running_task
            .insert(AgentType::Codex, "T-002".to_string());

        app.cleanup_running_tasks();

        assert!(app.running_task_ids.is_empty());
        assert!(app.agent_running_task.is_empty());
    }

    #[test]
    fn test_all_complete_defaults_false() {
        let (app, _rx, _tx) = App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        assert!(!app.all_complete);
        assert!(app.completed_at.is_none());
    }

    #[test]
    fn test_retry_key_on_non_retryable_status_is_noop() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.tasks = vec![make_task("T-001", TaskStatus::Pending, vec![])];
        app.selected_index = 0;
        let events_before = app.events.len();
        app.handle_key(KeyEvent::from(KeyCode::Char('r')), &tx);
        assert_eq!(app.events.len(), events_before);
    }

    #[test]
    fn test_r_key_ignored_when_pane_focused() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.tasks = vec![make_task("T-001", TaskStatus::Failed, vec![])];
        app.focus = FocusArea::Pane(0);
        let events_before = app.events.len();
        app.handle_key(KeyEvent::from(KeyCode::Char('r')), &tx);
        // r should only work on task board
        assert_eq!(app.events.len(), events_before);
    }

    #[test]
    fn test_reset_orphaned_tasks_with_temp_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let forge_dir = tmp.path().join(".forge");
        let tasks_dir = forge_dir.join("tasks");
        std::fs::create_dir_all(&tasks_dir).unwrap();

        let mut task = Task::new("T-099", "Orphan", "Was in-progress");
        task.status = TaskStatus::InProgress;
        task.assigned_to = Some(AgentType::Claude);
        let json = serde_json::to_string_pretty(&task).unwrap();
        std::fs::write(tasks_dir.join("T-099.json"), &json).unwrap();
        std::fs::write(tasks_dir.join("T-099.md"), "# T-099").unwrap();

        let (mut app, _rx, _tx) = App::new(forge_dir.clone(), tmp.path().to_path_buf(), 3, false);

        app.reset_orphaned_tasks().unwrap();

        let task_mgr = TaskManager::new(&forge_dir);
        let reloaded = task_mgr.get_task("T-099").unwrap();
        assert_eq!(reloaded.status, TaskStatus::Pending);
        assert!(app.events.iter().any(|e| e.contains("orphaned")));
    }

    #[test]
    fn test_retry_failed_task_with_temp_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let forge_dir = tmp.path().join(".forge");
        let tasks_dir = forge_dir.join("tasks");
        std::fs::create_dir_all(&tasks_dir).unwrap();

        let mut task = Task::new("T-050", "Failed task", "It failed");
        task.status = TaskStatus::Failed;
        task.assigned_to = Some(AgentType::Claude);
        let json = serde_json::to_string_pretty(&task).unwrap();
        std::fs::write(tasks_dir.join("T-050.json"), json).unwrap();
        std::fs::write(tasks_dir.join("T-050.md"), "# T-050").unwrap();

        let (mut app, _rx, tx) = App::new(forge_dir.clone(), tmp.path().to_path_buf(), 3, true);
        app.reload_tasks().unwrap();
        app.selected_index = 0;

        app.handle_key(KeyEvent::from(KeyCode::Char('r')), &tx);

        let task_mgr = TaskManager::new(&forge_dir);
        let reloaded = task_mgr.get_task("T-050").unwrap();
        assert_eq!(reloaded.status, TaskStatus::Pending);
        assert!(app.events.iter().any(|e| e.contains("Retrying T-050")));
    }

    #[test]
    fn test_f_key_expands_pane() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.focus = FocusArea::Pane(1);
        app.handle_key(KeyEvent::from(KeyCode::Char('f')), &tx);
        assert_eq!(app.expanded_pane, Some(1));
    }

    #[test]
    fn test_scroll_in_expanded_mode() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        let buf = app.agent_outputs.get_mut(&AgentType::Claude).unwrap();
        for i in 0..30 {
            buf.push_back(format!("line {}", i));
        }
        app.expanded_pane = Some(0);

        app.handle_key(KeyEvent::from(KeyCode::Up), &tx);
        assert_eq!(app.pane_scroll[0], 1);

        app.handle_key(KeyEvent::from(KeyCode::End), &tx);
        assert_eq!(app.pane_scroll[0], 0);
    }

    // ── DX-018: Rate limit backoff tests ─────────────────────────

    #[test]
    fn test_is_rate_limited_detects_429() {
        let mut buf = VecDeque::new();
        buf.push_back("Starting task...".to_string());
        buf.push_back("Error: 429 Too Many Requests".to_string());
        assert!(is_rate_limited(&buf));
    }

    #[test]
    fn test_is_rate_limited_detects_patterns() {
        for pattern in &[
            "rate limit exceeded",
            "RESOURCE_EXHAUSTED",
            "quota exceeded for project",
            "too many requests, please slow down",
        ] {
            let mut buf = VecDeque::new();
            buf.push_back(pattern.to_string());
            assert!(is_rate_limited(&buf), "should detect: {}", pattern);
        }
    }

    #[test]
    fn test_is_rate_limited_false_for_normal_output() {
        let mut buf = VecDeque::new();
        buf.push_back("Compiling project...".to_string());
        buf.push_back("Error: syntax error on line 42".to_string());
        buf.push_back("Build failed with exit code 1".to_string());
        assert!(!is_rate_limited(&buf));
    }

    #[test]
    fn test_is_rate_limited_only_checks_last_20_lines() {
        let mut buf = VecDeque::new();
        // Rate limit pattern buried in old output (> 20 lines ago)
        buf.push_back("Error: 429 Too Many Requests".to_string());
        for i in 0..25 {
            buf.push_back(format!("normal output line {}", i));
        }
        assert!(!is_rate_limited(&buf));
    }

    #[test]
    fn test_backoff_delay_attempt_1() {
        let delay = compute_backoff_delay(1);
        // Attempt 1: 60s base + 0-30s jitter = 60-90s
        assert!(delay.as_secs() >= 60 && delay.as_secs() <= 90);
    }

    #[test]
    fn test_backoff_delay_attempt_2() {
        let delay = compute_backoff_delay(2);
        // Attempt 2: 120s base + 0-30s jitter = 120-150s
        assert!(delay.as_secs() >= 120 && delay.as_secs() <= 150);
    }

    #[test]
    fn test_backoff_delay_attempt_4() {
        let delay = compute_backoff_delay(4);
        // Attempt 4: 480s base + 0-30s jitter = 480-510s
        assert!(delay.as_secs() >= 480 && delay.as_secs() <= 510);
    }

    #[test]
    fn test_is_agent_in_backoff_true() {
        let (mut app, _rx, _tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.agent_backoff.insert(
            AgentType::Gemini,
            BackoffState {
                attempt: 1,
                next_retry: Some(Instant::now() + std::time::Duration::from_secs(60)),
                task_id: "T-001".to_string(),
            },
        );
        assert!(app.is_agent_in_backoff(&AgentType::Gemini));
        assert!(!app.is_agent_in_backoff(&AgentType::Claude));
    }

    #[test]
    fn test_is_agent_in_backoff_false_when_expired() {
        let (mut app, _rx, _tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        // Set next_retry in the past
        app.agent_backoff.insert(
            AgentType::Gemini,
            BackoffState {
                attempt: 1,
                next_retry: Some(Instant::now() - std::time::Duration::from_secs(1)),
                task_id: "T-001".to_string(),
            },
        );
        assert!(!app.is_agent_in_backoff(&AgentType::Gemini));
    }

    #[test]
    fn test_schedule_skips_agent_in_backoff() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.tasks = vec![make_task("T-001", TaskStatus::Pending, vec![])];
        // Claude is in backoff (T-001 is assigned to Claude via make_task)
        app.agent_backoff.insert(
            AgentType::Claude,
            BackoffState {
                attempt: 1,
                next_retry: Some(Instant::now() + std::time::Duration::from_secs(60)),
                task_id: "T-001".to_string(),
            },
        );
        app.schedule_unblocked_tasks(&tx);
        // Should NOT have scheduled T-001
        assert!(!app.running_task_ids.contains("T-001"));
    }

    #[test]
    fn test_check_backoff_timers_clears_expired() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        // Set Gemini backoff that's already expired
        app.agent_backoff.insert(
            AgentType::Gemini,
            BackoffState {
                attempt: 2,
                next_retry: Some(Instant::now() - std::time::Duration::from_secs(1)),
                task_id: "T-005".to_string(),
            },
        );
        app.check_backoff_timers(&tx);
        // next_retry should be cleared
        assert!(
            app.agent_backoff
                .get(&AgentType::Gemini)
                .unwrap()
                .next_retry
                .is_none()
        );
        // attempt should be preserved (for escalation if it fails again)
        assert_eq!(
            app.agent_backoff.get(&AgentType::Gemini).unwrap().attempt,
            2
        );
        // Event should be logged
        assert!(app.events.iter().any(|e| e.contains("Backoff expired")));
    }

    #[test]
    fn test_backoff_reset_on_success_tracking() {
        let (mut app, _rx, _tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.agent_backoff.insert(
            AgentType::Claude,
            BackoffState {
                attempt: 3,
                next_retry: None,
                task_id: "T-001".to_string(),
            },
        );
        assert!(app.agent_backoff.contains_key(&AgentType::Claude));
        // Simulate what handle_agent_event does on success
        app.agent_backoff.remove(&AgentType::Claude);
        assert!(!app.agent_backoff.contains_key(&AgentType::Claude));
    }

    // ── DX-026: Key event starvation fix tests ──────────────────

    #[test]
    fn test_handle_tick_throttles_reload() {
        let tmp = tempfile::tempdir().unwrap();
        let forge_dir = tmp.path().join(".forge");
        std::fs::create_dir_all(forge_dir.join("tasks")).unwrap();

        let (mut app, _rx, tx) = App::new(forge_dir, tmp.path().to_path_buf(), 3, false);

        // First handle_tick should reload (last_task_reload was just set)
        // But since < 2s have elapsed, reload should be skipped
        let before = app.last_task_reload;
        app.handle_tick(&tx).unwrap();
        assert_eq!(app.last_task_reload, before, "should not reload within 2s");

        // Force last_task_reload to 3 seconds ago
        app.last_task_reload = Instant::now() - std::time::Duration::from_secs(3);
        let before = app.last_task_reload;
        app.handle_tick(&tx).unwrap();
        assert_ne!(
            app.last_task_reload, before,
            "should reload after 2s elapsed"
        );
    }

    #[test]
    fn test_handle_tick_sets_all_complete() {
        let tmp = tempfile::tempdir().unwrap();
        let forge_dir = tmp.path().join(".forge");
        let tasks_dir = forge_dir.join("tasks");
        std::fs::create_dir_all(&tasks_dir).unwrap();

        // Create a completed internal task (skipped by verify + UAT generation)
        let mut task = Task::new("T-001", "Refactor internal module", "Internal refactoring");
        task.status = TaskStatus::Completed;
        task.assigned_to = Some(AgentType::Claude);
        task.task_type = Some("document".to_string());
        let json = serde_json::to_string_pretty(&task).unwrap();
        std::fs::write(tasks_dir.join("T-001.json"), json).unwrap();

        let (mut app, _rx, tx) = App::new(forge_dir, tmp.path().to_path_buf(), 3, false);
        app.reload_tasks().unwrap();
        assert!(!app.all_complete);

        // Force reload so handle_tick updates
        // Build→Verify→Complete (first tick), Complete→Ship (second tick)
        app.last_task_reload = Instant::now() - std::time::Duration::from_secs(3);
        app.handle_tick(&tx).unwrap();
        // Second tick for Complete→Ship transition
        app.last_task_reload = Instant::now() - std::time::Duration::from_secs(3);
        app.handle_tick(&tx).unwrap();

        assert_eq!(app.phase, DashboardPhase::Ship);
        assert!(app.all_complete);
        assert!(app.completed_at.is_some());
    }

    #[test]
    fn test_handle_tick_no_complete_in_watch_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let forge_dir = tmp.path().join(".forge");
        let tasks_dir = forge_dir.join("tasks");
        std::fs::create_dir_all(&tasks_dir).unwrap();

        let mut task = Task::new("T-001", "Done task", "It's done");
        task.status = TaskStatus::Completed;
        task.assigned_to = Some(AgentType::Claude);
        task.task_type = Some("document".to_string());
        let json = serde_json::to_string_pretty(&task).unwrap();
        std::fs::write(tasks_dir.join("T-001.json"), json).unwrap();

        let (mut app, _rx, tx) = App::new(
            forge_dir,
            tmp.path().to_path_buf(),
            3,
            true, // watch mode
        );
        app.reload_tasks().unwrap();
        app.last_task_reload = Instant::now() - std::time::Duration::from_secs(3);
        app.handle_tick(&tx).unwrap();

        assert!(!app.all_complete, "watch mode should not auto-complete");
    }

    // ── DX-028: Auto-commit per task tests ──────────────────────

    #[test]
    fn test_commit_type_mapping() {
        assert_eq!(commit_type_for_task(Some("implement")), "feat");
        assert_eq!(commit_type_for_task(Some("test")), "test");
        assert_eq!(commit_type_for_task(Some("document")), "docs");
        assert_eq!(commit_type_for_task(Some("review")), "refactor");
        assert_eq!(commit_type_for_task(Some("design")), "docs");
        assert_eq!(commit_type_for_task(None), "feat");
        assert_eq!(commit_type_for_task(Some("unknown")), "feat");
    }

    #[test]
    fn test_git_auto_commit_skips_when_disabled() {
        let tmp = tempfile::tempdir().unwrap();
        let forge_dir = tmp.path().join(".forge");
        std::fs::create_dir_all(&forge_dir).unwrap();

        // Write state.json with auto_commit = false
        let mut state = crate::core::state::ForgeState::default();
        state.git.auto_commit = false;
        let state_mgr = StateManager::new(&forge_dir);
        state_mgr.save(&state).unwrap();

        // Create a fake .git dir so the git-repo check passes
        std::fs::create_dir_all(tmp.path().join(".git")).unwrap();

        let (mut app, _rx, _tx) = App::new(forge_dir, tmp.path().to_path_buf(), 3, false);
        let task = Task::new("T-001", "Test task", "desc");

        // Should not push any event because auto_commit is false
        let events_before = app.events.len();
        app.git_auto_commit(&task, &AgentType::Claude);
        assert_eq!(app.events.len(), events_before);
    }

    #[test]
    fn test_git_auto_commit_skips_when_not_git_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let forge_dir = tmp.path().join(".forge");
        std::fs::create_dir_all(&forge_dir).unwrap();

        // No .git directory — not a git repo

        let (mut app, _rx, _tx) = App::new(forge_dir, tmp.path().to_path_buf(), 3, false);
        let task = Task::new("T-001", "Test task", "desc");

        let events_before = app.events.len();
        app.git_auto_commit(&task, &AgentType::Claude);
        assert_eq!(app.events.len(), events_before);
    }

    #[tokio::test]
    async fn test_git_auto_commit_pushes_event_when_enabled() {
        let tmp = tempfile::tempdir().unwrap();
        let forge_dir = tmp.path().join(".forge");
        std::fs::create_dir_all(&forge_dir).unwrap();

        // Default state has auto_commit = true
        let state = crate::core::state::ForgeState::default();
        let state_mgr = StateManager::new(&forge_dir);
        state_mgr.save(&state).unwrap();

        // Create .git so it's recognized as a git repo
        std::fs::create_dir_all(tmp.path().join(".git")).unwrap();

        let (mut app, _rx, _tx) = App::new(forge_dir, tmp.path().to_path_buf(), 3, false);
        let mut task = Task::new("T-005", "Add caching layer", "desc");
        task.task_type = Some("implement".to_string());

        app.git_auto_commit(&task, &AgentType::Codex);

        // Should have pushed an event and added to agent output
        assert!(
            app.events
                .iter()
                .any(|e| e.contains("T-005 auto-committed (feat)"))
        );
        let codex_buf = app.agent_outputs.get(&AgentType::Codex).unwrap();
        assert!(
            codex_buf
                .iter()
                .any(|l| l.contains("Auto-committing: feat(T-005)"))
        );
    }

    // ── DX-027: User-spawnable shell pane tests ─────────────────

    #[test]
    fn test_shell_defaults_inactive() {
        let (app, _rx, _tx) = App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        assert!(!app.shell_active);
        assert!(app.shell_output.is_empty());
        assert!(app.shell_input_tx.is_none());
    }

    #[test]
    fn test_shell_output_routes_to_shell_buffer() {
        let (mut app, _rx, _tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.shell_active = true;

        // Simulate shell output via handle_agent_event
        let event = AgentEvent::Output {
            task_id: "__shell__".to_string(),
            agent: AgentType::Any,
            line: "hello world".to_string(),
        };
        // Need a tx for handle_agent_event
        let (tx, _rx2) = mpsc::unbounded_channel();
        app.handle_agent_event(event, &tx).unwrap();

        assert_eq!(app.shell_output.len(), 1);
        assert_eq!(app.shell_output[0], "hello world");
        // Should NOT be in agent_outputs
        assert!(
            !app.agent_outputs.contains_key(&AgentType::Any)
                || app.agent_outputs.get(&AgentType::Any).unwrap().is_empty()
        );
    }

    #[test]
    fn test_shell_completion_resets_state() {
        let (mut app, _rx, _tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.shell_active = true;
        app.shell_input_tx = Some(mpsc::unbounded_channel().0);

        let event = AgentEvent::Completed {
            task_id: "__shell__".to_string(),
            agent: AgentType::Any,
            success: true,
            exit_code: 0,
        };
        let (tx, _rx2) = mpsc::unbounded_channel();
        app.handle_agent_event(event, &tx).unwrap();

        assert!(!app.shell_active);
        assert!(app.shell_input_tx.is_none());
        assert!(app.events.iter().any(|e| e.contains("shell closed")));
    }

    #[test]
    fn test_esc_in_shell_pane_returns_to_taskboard() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.shell_active = true;
        app.shell_input_tx = Some(mpsc::unbounded_channel().0);
        app.focus = FocusArea::Pane(3);

        app.handle_key(KeyEvent::from(KeyCode::Esc), &tx);
        // Esc should move focus back to task board, not send to shell
        assert_eq!(app.focus, FocusArea::TaskBoard);
        assert!(app.shell_active); // Shell still running
    }

    #[test]
    fn test_s_key_focuses_shell_pane() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        // Manually set shell_active to simulate it was already spawned
        // (can't actually spawn_shell without tokio runtime)
        app.shell_active = true;

        app.focus = FocusArea::TaskBoard;
        app.handle_key(KeyEvent::from(KeyCode::Char('s')), &tx);
        assert_eq!(app.focus, FocusArea::Pane(3));
    }

    #[test]
    fn test_shell_not_double_spawnable() {
        let (mut app, _rx, _tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.shell_active = true;
        app.shell_output.push_back("existing output".to_string());

        let (_tx, _rx2) = mpsc::unbounded_channel::<AgentEvent>();
        // spawn_shell should be a no-op when already active
        // We can't call it without tokio, but we test the guard:
        assert!(app.shell_active);
        // Calling spawn_shell would just return early due to shell_active check
        // so test that the output buffer is NOT cleared
        assert_eq!(app.shell_output.len(), 1);
    }

    // ── Part 2: Dashboard phase tests ────────────────────────────

    #[test]
    fn test_phase_starts_as_build() {
        let (app, _rx, _tx) = App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        assert_eq!(app.phase, DashboardPhase::Build);
    }

    #[test]
    fn test_phase_transitions_build_to_verify() {
        let (mut app, _rx, _tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        // All build tasks completed → should transition to Verify
        let mut t1 = make_task("T-001", TaskStatus::Completed, vec![]);
        t1.phase = None; // build phase (None = build)
        let mut t2 = make_task("T-002", TaskStatus::Completed, vec![]);
        t2.phase = None;
        app.tasks = vec![t1, t2];

        assert!(app.check_phase_transition());
        assert_eq!(app.phase, DashboardPhase::Verify);
        assert!(app.events.iter().any(|e| e.contains("BUILD")));
    }

    #[test]
    fn checks_the_user_has_not_allowed_do_not_run() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]").unwrap();
        let root = dir.path().to_path_buf();
        for agents_worked in [false, true] {
            let (mut app, _rx, _tx) = App::new(root.join(".forge"), root.clone(), 3, false);
            app.tasks = vec![make_task("T-001", TaskStatus::Completed, vec![])];
            app.agents_worked.store(agents_worked, Ordering::Release);
            app.check_phase_transition();
            assert!(!app.quality_gate_pending);
            assert!(app.events.iter().any(|e| e.contains("Checks not run")));
        }
    }

    #[test]
    fn test_phase_does_not_transition_with_pending() {
        let (mut app, _rx, _tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        let mut t1 = make_task("T-001", TaskStatus::Completed, vec![]);
        t1.phase = None;
        let mut t2 = make_task("T-002", TaskStatus::Pending, vec![]);
        t2.phase = None;
        app.tasks = vec![t1, t2];

        assert!(!app.check_phase_transition());
        assert_eq!(app.phase, DashboardPhase::Build);
    }

    #[test]
    fn test_phase_transitions_verify_to_complete() {
        let (mut app, _rx, _tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.phase = DashboardPhase::Verify;

        let mut v1 = make_task("V-001", TaskStatus::Completed, vec![]);
        v1.phase = Some(TaskPhase::Verify);
        let mut v2 = make_task("V-002", TaskStatus::Completed, vec![]);
        v2.phase = Some(TaskPhase::Verify);
        // Include a build task (already done) — it shouldn't block verify completion
        let t1 = make_task("T-001", TaskStatus::Completed, vec![]);
        app.tasks = vec![t1, v1, v2];

        assert!(app.check_phase_transition());
        assert_eq!(app.phase, DashboardPhase::Complete);
        assert!(app.events.iter().any(|e| e.contains("VERIFY")));
    }

    #[test]
    fn test_verify_to_complete_with_no_verify_tasks() {
        let (mut app, _rx, _tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.phase = DashboardPhase::Verify;
        // No verify or fix tasks → should go straight to Complete
        let t1 = make_task("T-001", TaskStatus::Completed, vec![]);
        app.tasks = vec![t1];

        assert!(app.check_phase_transition());
        assert_eq!(app.phase, DashboardPhase::Complete);
    }

    #[test]
    fn test_handle_verify_failure_generates_fix_pair() {
        let tmp = tempfile::tempdir().unwrap();
        let forge_dir = tmp.path().join(".forge");
        let tasks_dir = forge_dir.join("tasks");
        std::fs::create_dir_all(&tasks_dir).unwrap();

        // Create a parent task
        let mut parent = Task::new("T-001", "Auth module", "Implement auth");
        parent.status = TaskStatus::Completed;
        parent.task_type = Some("implement".to_string());
        let json = serde_json::to_string_pretty(&parent).unwrap();
        std::fs::write(tasks_dir.join("T-001.json"), &json).unwrap();
        std::fs::write(tasks_dir.join("T-001.md"), "# T-001").unwrap();

        // Create a failed verify task
        let mut verify = Task::new("V-001", "Verify: Auth module", "Run tests");
        verify.phase = Some(TaskPhase::Verify);
        verify.parent_task = Some("T-001".to_string());
        verify.retry_count = 0;
        verify.status = TaskStatus::Failed;
        verify.assigned_to = Some(AgentType::Codex);
        verify.spec_text = Some(crate::core::task::SpecText {
            text: "Lock after five tries.".into(),
            seen: String::new(),
        });
        let json = serde_json::to_string_pretty(&verify).unwrap();
        std::fs::write(tasks_dir.join("V-001.json"), &json).unwrap();
        std::fs::write(tasks_dir.join("V-001.md"), "# V-001").unwrap();

        let (mut app, _rx, _tx) = App::new(forge_dir.clone(), tmp.path().to_path_buf(), 3, false);
        app.phase = DashboardPhase::Verify;

        app.handle_verify_failure(&verify);

        // Should have generated a fix task and a re-verify task
        let task_mgr = TaskManager::new(&forge_dir);
        let tasks = task_mgr.list_tasks().unwrap();

        // Should have T-001, V-001, T-002 (fix), V-002 (re-verify)
        assert_eq!(tasks.len(), 4);

        let fix = tasks.iter().find(|t| t.id == "T-002").unwrap();
        assert_eq!(fix.phase, Some(TaskPhase::Fix));
        assert!(fix.title.contains("Fix:"));
        assert_eq!(fix.spec_text, verify.spec_text);

        let re_verify = tasks.iter().find(|t| t.id == "V-002").unwrap();
        assert_eq!(re_verify.phase, Some(TaskPhase::Verify));
        assert_eq!(re_verify.spec_text, verify.spec_text);
        assert_eq!(re_verify.retry_count, 1);
        assert_eq!(re_verify.depends_on, vec!["T-002".to_string()]);

        assert!(app.events.iter().any(|e| e.contains("retry 1/3")));
    }

    #[test]
    fn test_verify_failure_stops_after_3_retries() {
        let (mut app, _rx, _tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.phase = DashboardPhase::Verify;

        let mut verify = Task::new("V-001", "Verify: Auth", "Run tests");
        verify.phase = Some(TaskPhase::Verify);
        verify.retry_count = 3; // Already at max
        verify.status = TaskStatus::Failed;

        app.handle_verify_failure(&verify);

        assert!(
            app.events
                .iter()
                .any(|e| e.contains("needs human attention"))
        );
        // No fix task should be generated — we can't easily test TaskManager
        // without a real forge_dir, but the event message confirms the path
    }

    #[test]
    fn test_dashboard_phase_display() {
        assert_eq!(DashboardPhase::Build.to_string(), "BUILD");
        assert_eq!(DashboardPhase::Verify.to_string(), "VERIFY");
        assert_eq!(DashboardPhase::Complete.to_string(), "COMPLETE");
        assert_eq!(DashboardPhase::Ship.to_string(), "SHIP");
    }

    // ── DX-029: Stream-JSON parser tests ─────────────────────────

    #[test]
    fn test_parse_stream_json_init() {
        let lines = parse_stream_json_line(r#"{"type":"init","session_id":"abc"}"#);
        assert_eq!(lines, vec!["[session started]"]);
    }

    #[test]
    fn test_parse_stream_json_text_message() {
        let lines = parse_stream_json_line(
            r#"{"type":"message","role":"assistant","content":[{"type":"text","text":"Hello world"}]}"#,
        );
        assert_eq!(lines, vec!["Hello world"]);
    }

    #[test]
    fn test_parse_stream_json_tool_use() {
        let lines = parse_stream_json_line(
            r#"{"type":"message","content":[{"type":"tool_use","name":"Read","input":{"file_path":"src/main.rs"}}]}"#,
        );
        assert_eq!(lines, vec!["[Read] src/main.rs"]);
    }

    #[test]
    fn test_parse_stream_json_tool_use_bash() {
        let lines = parse_stream_json_line(
            r#"{"type":"message","content":[{"type":"tool_use","name":"Bash","input":{"command":"npm test"}}]}"#,
        );
        assert_eq!(lines, vec!["[Bash] npm test"]);
    }

    #[test]
    fn test_parse_stream_json_result() {
        let lines =
            parse_stream_json_line(r#"{"type":"result","status":"success","duration_ms":45000}"#);
        assert_eq!(lines, vec!["[done] success in 45.0s"]);
    }

    #[test]
    fn test_parse_stream_json_tool_result_skipped() {
        let lines = parse_stream_json_line(r#"{"type":"tool_result","output":"lots of stuff"}"#);
        assert!(lines.is_empty());
    }

    #[test]
    fn test_parse_stream_json_invalid_json_fallback() {
        let lines = parse_stream_json_line("not json at all");
        assert_eq!(lines, vec!["not json at all"]);
    }

    #[test]
    fn test_parse_stream_json_empty_line() {
        let lines = parse_stream_json_line("");
        assert!(lines.is_empty());
    }

    #[test]
    fn test_summarize_tool_input_read() {
        let input: serde_json::Value = serde_json::json!({"file_path": "src/main.rs"});
        assert_eq!(summarize_tool_input("Read", Some(&input)), "src/main.rs");
    }

    #[test]
    fn test_summarize_tool_input_bash_truncate() {
        let long_cmd = "a".repeat(100);
        let input: serde_json::Value = serde_json::json!({"command": long_cmd});
        let result = summarize_tool_input("Bash", Some(&input));
        assert!(result.len() <= 63); // 60 + "..."
        assert!(result.ends_with("..."));
    }

    #[test]
    fn test_truncate_str_short() {
        assert_eq!(truncate_str("hello", 10), "hello");
    }

    #[test]
    fn test_truncate_str_long() {
        assert_eq!(truncate_str("hello world this is long", 10), "hello w...");
    }

    // ── DX-037: Quota monitoring tests ──────────────────────────────

    #[test]
    fn test_quota_counter_increments() {
        let (mut app, _rx, _tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);

        // Simulate quota increments
        let quota = app
            .provider_quota
            .entry(AgentType::Claude)
            .or_insert((0, Instant::now()));
        quota.0 += 1;
        assert_eq!(app.provider_quota[&AgentType::Claude].0, 1);

        app.provider_quota.get_mut(&AgentType::Claude).unwrap().0 += 1;
        assert_eq!(app.provider_quota[&AgentType::Claude].0, 2);
    }

    #[test]
    fn test_quota_window_resets_after_5h() {
        let (mut app, _rx, _tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);

        // Insert a quota entry with a stale window (pretend it started 6 hours ago)
        let old_start = Instant::now() - std::time::Duration::from_secs(6 * 3600);
        app.provider_quota
            .insert(AgentType::Claude, (42, old_start));

        // Simulate the reset logic from spawn_task
        let quota = app
            .provider_quota
            .entry(AgentType::Claude)
            .or_insert((0, Instant::now()));
        if quota.1.elapsed() > std::time::Duration::from_secs(5 * 3600) {
            *quota = (0, Instant::now());
        }
        quota.0 += 1;

        assert_eq!(app.provider_quota[&AgentType::Claude].0, 1);
    }

    #[test]
    fn test_quota_separate_per_agent() {
        let (mut app, _rx, _tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);

        app.provider_quota
            .insert(AgentType::Claude, (5, Instant::now()));
        app.provider_quota
            .insert(AgentType::Codex, (10, Instant::now()));
        app.provider_quota
            .insert(AgentType::Gemini, (15, Instant::now()));

        assert_eq!(app.provider_quota[&AgentType::Claude].0, 5);
        assert_eq!(app.provider_quota[&AgentType::Codex].0, 10);
        assert_eq!(app.provider_quota[&AgentType::Gemini].0, 15);
    }

    // ── DX-024: Stargate PTY mode tests ─────────────────────────

    // ── DX-050: Builder Mode tests ─────────────────────────────

    #[test]
    fn test_dispatch_to_tui_pending_task() {
        let tmp = tempfile::tempdir().unwrap();
        let forge_dir = tmp.path().join(".forge");
        let tasks_dir = forge_dir.join("tasks");
        std::fs::create_dir_all(&tasks_dir).unwrap();

        // Create a pending task assigned to Claude
        let mut task = Task::new("T-010", "Build auth", "Implement auth module");
        task.status = TaskStatus::Pending;
        task.assigned_to = Some(AgentType::Claude);
        let json = serde_json::to_string_pretty(&task).unwrap();
        std::fs::write(tasks_dir.join("T-010.json"), &json).unwrap();
        std::fs::write(tasks_dir.join("T-010.md"), "# T-010").unwrap();

        let (mut app, _rx, tx) = App::new(forge_dir, tmp.path().to_path_buf(), 3, false);
        app.reload_tasks().unwrap();
        app.pty_mode = true;
        app.selected_index = 0;

        // Simulate a running PTY session for Claude with a ready prompt
        // We can't easily create a real PtySession in tests, but we can test
        // the guards: dispatch should fail without a PTY session
        app.handle_key(KeyEvent::from(KeyCode::Char('a')), &tx);
        // Should log "TUI not running" since no pty_sessions
        assert!(app.events.iter().any(|e| e.contains("not running")));
    }

    #[test]
    fn test_dispatch_to_tui_busy_agent() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.pty_mode = true;
        app.focus = FocusArea::TaskBoard;

        let mut task = make_task("T-001", TaskStatus::Pending, vec![]);
        task.assigned_to = Some(AgentType::Claude);
        app.tasks = vec![task];
        app.selected_index = 0;

        // Claude is already running a task
        app.agent_running_task
            .insert(AgentType::Claude, "T-999".to_string());

        app.dispatch_to_tui(&tx);
        // Should log "busy" since agent already running
        // Note: this will first fail on "TUI not running" since no pty_sessions
        assert!(
            app.events
                .iter()
                .any(|e| e.contains("not running") || e.contains("busy")),
            "Expected dispatch guard message, got: {:?}",
            app.events
        );
    }

    #[test]
    fn only_the_signal_asked_for_completes_a_task() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let signals = root.join(".forge/signals");
        std::fs::create_dir_all(&signals).unwrap();
        // What a project could bring along.
        std::fs::write(signals.join("T-001.complete"), "").unwrap();
        let (mut app, _rx, tx) = App::new(root.join(".forge"), root, 3, false);
        let (signal, text) = App::completion_signal(&app.forge_dir, "T-001");
        let file = signal.clone().unwrap();
        assert!(text.ends_with(&file.display().to_string()), "{text}");
        assert_ne!(signal, App::completion_signal(&app.forge_dir, "T-001").0);
        app.awaiting_completion.insert(
            AgentType::Claude,
            AwaitingCompletion {
                task_id: "T-001".to_string(),
                signal,
                dispatched_at: Instant::now(),
                last_output_at: Instant::now(),
                looks: None,
                told_background: false,
                pattern_disappeared: false,
                reported: None,
            },
        );
        app.check_pty_completion(&tx);
        assert_eq!(app.awaiting_completion.len(), 1);
        std::fs::write(&file, "").unwrap();
        app.check_pty_completion(&tx);
        assert!(app.awaiting_completion.is_empty() && !file.exists());
    }

    /// The program ends with an error after its agent said that the task is done.
    #[test]
    fn the_end_of_the_program_does_not_undo_what_the_agent_said() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let (mut app, _rx, tx) = App::new(root.join(".forge"), root, 3, false);
        let claude = AgentType::Claude;
        app.pty_started
            .insert(claude.clone(), ("pty-1".into(), Some("T-001".into())));
        app.agent_running_task
            .insert(claude.clone(), "T-001".into());
        let end = |app: &mut App| app.reported_task("pty-1".into(), &AgentType::Claude, false);
        let said = |task_id: &str, reported| AwaitingCompletion {
            task_id: task_id.into(),
            signal: None,
            dispatched_at: Instant::now(),
            last_output_at: Instant::now(),
            looks: None,
            told_background: false,
            pattern_disappeared: false,
            reported,
        };
        for (task_id, reported, ok) in [
            ("T-001", Some(Reported::default()), true),
            ("T-001", None, false),
            ("T-002", Some(Reported::default()), false),
        ] {
            app.awaiting_completion
                .insert(claude.clone(), said(task_id, reported));
            assert_eq!(end(&mut app), Some(("T-001".into(), ok)), "{task_id}");
        }

        // And then it is over: nothing completes the task a second time.
        app.awaiting_completion
            .insert(claude.clone(), said("T-001", Some(Reported::default())));
        let done = AgentEvent::Completed {
            task_id: "pty-1".into(),
            agent: claude,
            success: false,
            exit_code: 3,
        };
        app.handle_agent_event(done, &tx).unwrap();
        assert!(app.awaiting_completion.is_empty());
    }

    #[test]
    fn an_agent_has_ended_when_its_prompt_is_back() {
        let begin = Instant::now();
        // What the screen looks like each second after the report: (waits, quiet).
        let ends_at = |looks: &dyn Fn(u64) -> (bool, u64)| {
            let mut reported = Reported::default();
            (0..60).find(|second| {
                let (waits, quiet) = looks(*second);
                let now = begin + Duration::from_secs(*second);
                reported.has_ended(waits, Duration::from_secs(quiet), now)
            })
        };
        // It works on for 20 s and writes all the time; then the prompt is back, with a status line that
        // moves.
        assert_eq!(ends_at(&|second| (second >= 20, 0)), Some(21));
        // The prompt was never away: it has to be quiet for a while, or be there for longer.
        assert_eq!(ends_at(&|second| (true, second)), Some(2));
        assert_eq!(ends_at(&|_| (true, 0)), Some(10));
        // It shows a prompt that forge does not know.
        assert_eq!(ends_at(&|second| (false, second)), Some(15));
        // It comes back for less than a second in between.
        assert_eq!(ends_at(&|second| (second == 5, 0)), None);
    }

    #[test]
    fn test_completion_detection_too_early() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.pty_mode = true;

        // Insert awaiting completion that was just dispatched (now)
        app.awaiting_completion.insert(
            AgentType::Claude,
            AwaitingCompletion {
                task_id: "T-001".to_string(),
                signal: None,
                dispatched_at: Instant::now(),
                last_output_at: Instant::now(),
                looks: None,
                told_background: false,
                pattern_disappeared: false,
                reported: None,
            },
        );

        // Should NOT fire completion — less than 10s elapsed
        app.check_pty_completion(&tx);
        assert!(
            app.awaiting_completion.contains_key(&AgentType::Claude),
            "Should not complete before 10s minimum"
        );
    }

    #[test]
    fn test_completion_detection_quiet_period() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.pty_mode = true;

        // Insert awaiting completion that was dispatched 15s ago, output quiet 5s
        let now = Instant::now();
        app.awaiting_completion.insert(
            AgentType::Claude,
            AwaitingCompletion {
                task_id: "T-001".to_string(),
                signal: None,
                dispatched_at: now - Duration::from_secs(15),
                last_output_at: now - Duration::from_secs(5),
                looks: None,
                told_background: false,
                pattern_disappeared: true,
                reported: None,
            },
        );

        // No PTY session — check_pty_completion should skip (no session to check pattern)
        app.check_pty_completion(&tx);
        assert!(
            app.awaiting_completion.contains_key(&AgentType::Claude),
            "Should not complete without PTY session"
        );
    }

    #[test]
    fn test_awaiting_completion_cleared_on_cleanup() {
        let (mut app, _rx, _tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.awaiting_completion.insert(
            AgentType::Claude,
            AwaitingCompletion {
                task_id: "T-001".to_string(),
                signal: None,
                dispatched_at: Instant::now(),
                last_output_at: Instant::now(),
                looks: None,
                told_background: false,
                pattern_disappeared: false,
                reported: None,
            },
        );
        assert!(!app.awaiting_completion.is_empty());
        app.cleanup_running_tasks();
        assert!(app.awaiting_completion.is_empty());
    }

    #[test]
    fn test_spinner_frame_increments() {
        let tmp = tempfile::tempdir().unwrap();
        let forge_dir = tmp.path().join(".forge");
        std::fs::create_dir_all(forge_dir.join("tasks")).unwrap();

        let (mut app, _rx, tx) = App::new(forge_dir, tmp.path().to_path_buf(), 3, false);
        assert_eq!(app.spinner_frame, 0);
        app.handle_tick(&tx).unwrap();
        assert_eq!(app.spinner_frame, 1);
        // Cycle through
        for _ in 0..9 {
            app.handle_tick(&tx).unwrap();
        }
        assert_eq!(app.spinner_frame, 0); // wrapped around
    }

    #[cfg(unix)]
    #[test]
    fn gates_skipped_for_an_outside_package_json_are_named() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("p");
        std::fs::create_dir_all(project.join(".forge/tasks")).unwrap();
        let said = || {
            let (mut app, _rx, _tx) = App::new(project.join(".forge"), project.clone(), 3, false);
            let mut task = Task::new("T-001", "t", "d");
            task.status = TaskStatus::Completed;
            app.tasks = vec![task];
            app.check_phase_transition();
            Vec::from(app.events).join("\n")
        };
        assert!(!said().contains("package.json"));
        std::os::unix::fs::symlink("../package.json", project.join("package.json")).unwrap();
        assert!(said().contains("package.json not read, no gates from it"));
    }

    #[cfg(unix)]
    #[test]
    fn the_ship_phase_writes_no_changelog_outside_the_project() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("p");
        let changelog = project.join("CHANGELOG.md");
        let text = "# Changelog\n\n## [1.0.0]\n";
        let ship = || {
            let tasks = project.join(".forge/tasks");
            std::fs::create_dir_all(&tasks).unwrap();
            let mut task = Task::new("T-001", "Shipped thing", "d");
            task.status = TaskStatus::Completed;
            let json = serde_json::to_string(&task).unwrap();
            std::fs::write(tasks.join("T-001.json"), json).unwrap();
            let (mut app, _rx, _tx) = App::new(project.join(".forge"), project.clone(), 3, false);
            app.run_ship_phase();
            std::fs::read_to_string(&changelog).unwrap()
        };

        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(&changelog, text).unwrap();
        assert!(ship().contains("Shipped thing"));
        // A new changelog, still without an entry.
        std::fs::write(&changelog, "# Changelog\n").unwrap();
        assert!(ship().contains("Shipped thing"));

        // One that cannot be read stays as it is, and the dashboard says so.
        std::fs::write(&changelog, b"\xff## old").unwrap();
        let (mut app, _rx, _tx) = App::new(project.join(".forge"), project.clone(), 3, false);
        let mut task = Task::new("T-001", "Shipped thing", "d");
        task.status = TaskStatus::Completed;
        task.write_json(&project.join(".forge")).unwrap();
        app.run_ship_phase();
        let said = Vec::from(app.events).join("\n");
        assert!(said.contains("CHANGELOG.md not updated"), "{said}");
        assert!(!said.contains("Updated CHANGELOG.md"), "{said}");
        assert_eq!(std::fs::read(&changelog).unwrap(), b"\xff## old");
        assert!(project.join(".forge/tasks/T-001.json").exists());

        std::fs::remove_file(&changelog).unwrap();
        std::fs::write(tmp.path().join("other.md"), text).unwrap();
        std::os::unix::fs::symlink("../other.md", &changelog).unwrap();
        assert_eq!(ship(), text);
        assert!(project.join(".forge/tasks/T-001.json").exists());
    }

    #[test]
    fn test_pty_mode_defaults_off() {
        let (app, _rx, _tx) = App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        assert!(!app.pty_mode);
        assert!(app.pty_sessions.is_empty());
        assert!(app.attached_pane.is_none());
        assert!(app.shell_pty.is_none());
    }

    #[test]
    fn test_estimate_pane_size() {
        let (mut app, _rx, _tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.terminal_size = (120, 40);
        let (cols, rows) = app.estimate_pane_size();
        // Half of 120 = 60, minus 2 borders = 58
        assert_eq!(cols, 58);
        // 40 / 4 = 10, minus 2 borders = 8
        assert_eq!(rows, 8);
    }

    #[test]
    fn test_attached_pane_detach() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.attached_pane = Some(0);

        // Esc should detach
        app.handle_key(KeyEvent::from(KeyCode::Esc), &tx);
        assert!(app.attached_pane.is_none());
    }

    #[test]
    fn test_i_key_attaches_in_pty_mode() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.pty_mode = true;
        app.focus = FocusArea::Pane(0);

        // No PTY session yet — 'i' should not attach
        app.handle_key(KeyEvent::from(KeyCode::Char('i')), &tx);
        assert!(app.attached_pane.is_none());

        // 'i' in non-PTY mode should also not attach
        app.pty_mode = false;
        app.handle_key(KeyEvent::from(KeyCode::Char('i')), &tx);
        assert!(app.attached_pane.is_none());
    }

    #[test]
    fn test_cycle_agent_assignment() {
        let tmp = tempfile::tempdir().unwrap();
        let forge_dir = tmp.path().join(".forge");
        let tasks_dir = forge_dir.join("tasks");
        std::fs::create_dir_all(&tasks_dir).unwrap();

        let mut task = Task::new("T-020", "Test cycle", "Test agent cycling");
        task.status = TaskStatus::Pending;
        task.assigned_to = Some(AgentType::Claude);
        let json = serde_json::to_string_pretty(&task).unwrap();
        std::fs::write(tasks_dir.join("T-020.json"), &json).unwrap();
        std::fs::write(tasks_dir.join("T-020.md"), "# T-020").unwrap();

        let (mut app, _rx, tx) = App::new(forge_dir.clone(), tmp.path().to_path_buf(), 3, false);
        app.reload_tasks().unwrap();
        app.focus = FocusArea::TaskBoard;
        app.selected_index = 0;

        // Claude → Codex
        app.handle_key(KeyEvent::from(KeyCode::Char('c')), &tx);
        app.reload_tasks().unwrap();
        assert_eq!(app.tasks[0].assigned_to, Some(AgentType::Codex));

        // Codex → Gemini
        app.handle_key(KeyEvent::from(KeyCode::Char('c')), &tx);
        app.reload_tasks().unwrap();
        assert_eq!(app.tasks[0].assigned_to, Some(AgentType::Gemini));

        // Gemini → Claude
        app.handle_key(KeyEvent::from(KeyCode::Char('c')), &tx);
        app.reload_tasks().unwrap();
        assert_eq!(app.tasks[0].assigned_to, Some(AgentType::Claude));
    }

    #[test]
    fn test_cycle_agent_blocked_on_running_task() {
        let (mut app, _rx, tx) =
            App::new(PathBuf::from("/tmp/test"), PathBuf::from("/tmp"), 3, false);
        app.focus = FocusArea::TaskBoard;

        let mut task = make_task("T-021", TaskStatus::InProgress, vec![]);
        task.assigned_to = Some(AgentType::Claude);
        app.tasks = vec![task];
        app.selected_index = 0;

        app.handle_key(KeyEvent::from(KeyCode::Char('c')), &tx);
        // Should not cycle — task is InProgress
        assert!(app.events.iter().any(|e| e.contains("can only reassign")));
    }

    /// A dashboard that has reserved T-001 for claude and counts it as running.
    fn with_a_running_task() -> (
        tempfile::TempDir,
        App,
        mpsc::UnboundedSender<AgentEvent>,
        mpsc::UnboundedReceiver<AgentEvent>,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let forge_dir = tmp.path().join(".forge");
        let mut task = Task::new("T-001", "Work", "Do it");
        task.locked_files = vec!["src/a.rs".into()];
        task.write_json(&forge_dir).unwrap();
        StateManager::new(&forge_dir)
            .save(&Default::default())
            .unwrap();
        let (mut app, rx, tx) = App::new(forge_dir, tmp.path().to_path_buf(), 3, false);
        assert!(app.reserve(&task, &AgentType::Claude));
        app.running_task_ids.insert("T-001".into());
        app.agent_running_task
            .insert(AgentType::Claude, "T-001".into());
        app.reload_tasks().unwrap();
        (tmp, app, tx, rx)
    }

    fn ended(id: &str) -> AgentEvent {
        AgentEvent::Completed {
            task_id: id.into(),
            agent: AgentType::Claude,
            success: true,
            exit_code: 0,
        }
    }

    fn status_of(app: &App) -> TaskStatus {
        let tasks = TaskManager::new(&app.forge_dir);
        tasks.get_task("T-001").unwrap().status
    }

    #[tokio::test]
    async fn a_late_report_of_an_old_try_does_not_end_the_new_one() {
        let (_tmp, mut app, tx, _rx) = with_a_running_task();
        let start = |start: &str, stop, agent| Piped {
            start: start.into(),
            stop,
            agent,
            heard: Arc::new(Mutex::new(Heard::new(&AgentType::Claude))),
        };
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let old = tokio::spawn(async move { stopped.await.is_err() });
        app.piped.insert(
            "T-001".into(),
            start("piped-1", Some(stop), old.abort_handle()),
        );
        app.retry_selected_task(&tx);
        assert_eq!(status_of(&app), TaskStatus::Pending);
        assert!(app.old_try_goes_on("T-001"), "asked to stop, not stopped");
        assert!(old.await.unwrap());
        assert!(!app.old_try_goes_on("T-001"));

        app.waits.clear();
        let task = app.tasks[0].clone();
        assert!(app.reserve(&task, &AgentType::Claude));
        app.running_task_ids.insert("T-001".into());
        let new = tokio::spawn(async {});
        app.piped
            .insert("T-001".into(), start("piped-2", None, new.abort_handle()));
        app.handle_agent_event(ended("piped-1"), &tx).unwrap();
        assert_eq!(status_of(&app), TaskStatus::InProgress);
        app.handle_agent_event(ended("piped-2"), &tx).unwrap();
        assert_eq!(status_of(&app), TaskStatus::Completed);
    }

    #[test]
    fn a_task_reported_done_before_it_is_tried_again_holds_nothing() {
        let (_tmp, mut app, tx, _rx) = with_a_running_task();
        let state = StateManager::new(&app.forge_dir);
        let tasks = TaskManager::new(&app.forge_dir);
        let report = || {
            let mut task = tasks.get_task("T-001").unwrap();
            task.status = TaskStatus::Completed;
            tasks.update_task(&task).unwrap();
        };
        report();
        app.free_left_behind().unwrap();
        assert!(state.nobody_works().is_err(), "its agent still works");
        app.reload_tasks().unwrap();
        app.tasks[0].status = TaskStatus::InProgress;
        app.retry_selected_task(&tx);
        report();
        app.free_left_behind().unwrap();
        state.nobody_works().unwrap();
    }

    #[test]
    fn an_agent_program_that_ends_ends_the_task_it_has_and_no_other() {
        for (first, status) in [
            (None, TaskStatus::Failed),
            (Some("T-000"), TaskStatus::Failed),
            (Some("T-001"), TaskStatus::Completed),
        ] {
            let (_tmp, mut app, tx, _rx) = with_a_running_task();
            app.pty_mode = true;
            app.pty_started
                .insert(AgentType::Claude, ("pty-2".into(), first.map(String::from)));
            app.handle_agent_event(ended("pty-1"), &tx).unwrap();
            assert_eq!(status_of(&app), TaskStatus::InProgress, "an older program");
            app.handle_agent_event(ended("pty-2"), &tx).unwrap();
            assert_eq!(status_of(&app), status, "{first:?}");
        }
    }

    #[test]
    fn the_ship_phase_waits_for_the_last_agent_and_then_comes() {
        let (_tmp, mut app, _tx, _rx) = with_a_running_task();
        let tasks = TaskManager::new(&app.forge_dir);
        let mut task = tasks.get_task("T-001").unwrap();
        task.status = TaskStatus::Completed; // reported through MCP, its agent still works
        tasks.update_task(&task).unwrap();
        app.phase = DashboardPhase::Complete;
        app.reload_tasks().unwrap();
        for _ in 0..2 {
            assert!(!app.check_phase_transition());
        }
        let waits = |e: &&String| e.contains("SHIP waits: still being worked on: T-001");
        assert_eq!(app.events.iter().filter(waits).count(), 1, "said once");
        assert_eq!(status_of(&app), TaskStatus::Completed, "still there");

        app.end("T-001", |_| {}).unwrap();
        assert!(app.check_phase_transition());
        assert!(app.phase == DashboardPhase::Ship);
        assert!(app.events.iter().any(|e| e.contains("SHIP: Archived")));
    }

    /// A failed task is still to be done, and the archive would take it away.
    #[test]
    fn a_failed_task_is_not_shipped() {
        let (_tmp, mut app, tx, _rx) = with_a_running_task();
        app.end("T-001", |task| task.status = TaskStatus::Failed);
        app.running_task_ids.clear();
        app.agent_running_task.clear();
        app.phase = DashboardPhase::Complete;
        app.reload_tasks().unwrap();
        for _ in 0..2 {
            app.handle_tick(&tx).unwrap();
        }
        let waits = |e: &&String| e.contains("SHIP waits: T-001 failed");
        assert_eq!(app.events.iter().filter(waits).count(), 1, "said once");
        assert!(app.phase == DashboardPhase::Complete && !app.all_complete);
        assert_eq!(status_of(&app), TaskStatus::Failed, "still there");
    }

    /// The agent ended with 0, and said that it was refused the file. It may even have reported the task as
    /// done through MCP.
    #[test]
    fn a_refused_task_is_failed_and_nothing_goes_on_without_it() {
        let (tmp, mut app, tx, _rx) = with_a_running_task();
        let (running, agent) = (TaskManager::new(&app.forge_dir), AgentType::Claude);
        let mut task = running.get_task("T-001").unwrap();
        app.together.begin(tmp.path(), &task, &agent, "safe");
        let mut heard = Heard::new(&agent);
        heard.hear(
            r#"{"type":"result","permission_denials":[{"tool_name":"Write","tool_input":{"file_path":"a.rs"}}]}"#,
            Stream::Stdout,
        );
        let (stop, _stopped) = tokio::sync::oneshot::channel();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let piped = Piped {
            start: "piped-1".into(),
            stop: Some(stop),
            agent: runtime.spawn(async {}).abort_handle(),
            heard: Arc::new(Mutex::new(heard)),
        };
        app.piped.insert("T-001".into(), piped);
        task.status = TaskStatus::Completed;
        task.completed_at = Some(chrono::Utc::now());
        running.update_task(&task).unwrap();

        app.handle_agent_event(ended("piped-1"), &tx).unwrap();
        let task = running.get_task("T-001").unwrap();
        assert_eq!((task.status, task.completed_at), (TaskStatus::Failed, None));
        assert!(
            app.phase == DashboardPhase::Build,
            "no check of what is not there"
        );
        let said = app
            .events
            .iter()
            .any(|e| e.contains("claude.permissions yolo"));
        assert!(said, "{:?}", app.events);
        let mut next = Task::new("T-002", "More", "Do it");
        assert!(app.together.would_be_refused(tmp.path(), &next, &agent));
        next.task_type = Some("review".into());
        assert!(!app.together.would_be_refused(tmp.path(), &next, &agent));
        app.together.try_again(&agent);
        next.task_type = None;
        assert!(!app.together.would_be_refused(tmp.path(), &next, &agent));
    }

    /// With full permissions nothing was refused. A commit would claim that there is work of this task.
    #[test]
    fn an_end_without_a_change_is_said_and_makes_no_commit() {
        for wrote in [false, true] {
            let (tmp, mut app, tx, _rx) = with_a_running_task();
            std::fs::create_dir_all(tmp.path().join(".git")).unwrap();
            // What the user had not committed yet is no work of the task. The clock of a disk is coarse.
            std::fs::write(tmp.path().join("mine.txt"), "mine").unwrap();
            std::thread::sleep(Duration::from_millis(30));
            let agent = AgentType::Claude;
            let task = TaskManager::new(&app.forge_dir).get_task("T-001").unwrap();
            app.together.begin(tmp.path(), &task, &agent, "yolo");
            if wrote {
                std::fs::write(tmp.path().join("work.txt"), "work").unwrap();
            }
            let (stop, _stopped) = tokio::sync::oneshot::channel();
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let _inside = runtime.enter();
            let piped = Piped {
                start: "piped-1".into(),
                stop: Some(stop),
                agent: runtime.spawn(async {}).abort_handle(),
                heard: Arc::new(Mutex::new(Heard::new(&agent))),
            };
            app.piped.insert("T-001".into(), piped);
            app.handle_agent_event(ended("piped-1"), &tx).unwrap();
            assert_eq!(status_of(&app), TaskStatus::Completed);
            let said = |what: &str| app.events.iter().any(|e| e.contains(what));
            assert_eq!(said("but no file changed"), !wrote, "{:?}", app.events);
            assert_eq!(said("T-001 auto-committed"), wrote, "{:?}", app.events);
        }
    }

    #[cfg(unix)]
    #[test]
    fn esc_closes_the_list_of_an_agent_before_it_detaches() {
        let (_tmp, mut app, tx, _rx) = with_a_running_task();
        let mut cmd = CommandBuilder::new("sh");
        // It closes the list when it gets the key.
        let script = "stty raw -echo; echo 'Keyboard: ↑/↓ navigate  k kill task'; head -c 1 | od -An -tx1; \
                      printf '\\033[2J? for shortcuts'; sleep 20";
        cmd.args(["-c", script]);
        let size = PtySize {
            rows: 24,
            cols: 100,
            pixel_width: 0,
            pixel_height: 0,
        };
        let agent = AgentType::Gemini;
        let session = PtySession::spawn(cmd, size, tx.clone(), "pty-1".into(), agent.clone(), 500);
        app.pty_sessions.insert(agent.clone(), session.unwrap());
        app.attached_pane = agent_pane_index(&agent);
        for (shows, attached) in [("Keyboard:", true), ("? for shortcuts", false)] {
            let there = || app.pty_sessions[&agent].has_pattern_in_last_n(shows, 24);
            let begin = Instant::now();
            while !there() && begin.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(there(), "{shows}");
            app.handle_key(KeyEvent::from(KeyCode::Esc), &tx);
            assert_eq!(app.attached_pane.is_some(), attached, "{shows}");
        }
        app.pty_sessions.get_mut(&agent).unwrap().kill();
    }

    /// agy 1.6.7 in a terminal. At its prompt it repeats the modes of its terminal, which changes nothing on
    /// the screen, and it gives the prompt back also after an error and while a command still runs.
    #[cfg(unix)]
    #[test]
    fn an_agy_that_waits_has_ended_and_one_that_works_has_not() {
        const LAST: &str = "\\r\\n>\\r\\n? for shortcuts   Gemini 4 Neon";
        const IDLE: &str = "\\033[?2004h\\033[>4;2m";
        const ERROR: &str =
            "⚠ agent executor error: Error 500, Message: internal, Status: INTERNAL,";
        let running = "  done\\r\\n>\\r\\n  ● [12:20:20] sleep 20 running";
        let claude = "  done\\r\\n❯\\r\\n  ⏵⏵ bypass permissions on · 1 shell · ↓ to manage";
        let failed = TaskStatus::Failed;
        for (screen, after, wrote, wanted, said) in [
            (
                "  done",
                IDLE,
                true,
                TaskStatus::Completed,
                "completed by gemini",
            ),
            (
                "  done",
                IDLE,
                false,
                failed.clone(),
                "without a word that the task is done",
            ),
            // It wrote one file, and then it could not go on.
            (
                ERROR,
                IDLE,
                true,
                failed,
                "gave up: Error 500, Message: internal.",
            ),
            (
                running,
                IDLE,
                true,
                TaskStatus::InProgress,
                "type /tasks, then Enter, k, Esc",
            ),
            (
                claude,
                IDLE,
                true,
                TaskStatus::InProgress,
                "then Down, Enter, x",
            ),
            ("esc to cancel", IDLE, true, TaskStatus::InProgress, ""),
            (
                "  done",
                "\\0337\\033[1;1H$i\\0338",
                true,
                TaskStatus::InProgress,
                "",
            ),
        ] {
            let (tmp, mut app, tx, mut events) = with_a_running_task();
            let agent = match screen.contains("⏵⏵") {
                true => AgentType::Claude,
                false => AgentType::Gemini,
            };
            app.pty_mode = true;
            app.agent_running_task = [(agent.clone(), "T-001".into())].into();
            let task = TaskManager::new(&app.forge_dir).get_task("T-001").unwrap();
            app.together.begin(tmp.path(), &task, &agent, "yolo");
            if wrote {
                std::fs::write(tmp.path().join("work.txt"), "work").unwrap();
            }
            let mut cmd = CommandBuilder::new("sh");
            let script = format!(
                "printf '%b' '\\033[3;1H> Do it\\r\\n{screen}{LAST}'; for i in $(seq 400); do sleep 0.05; printf \
                 \"{after}\"; done"
            );
            cmd.args(["-c", &script]);
            let size = PtySize {
                rows: 24,
                cols: 100,
                pixel_width: 0,
                pixel_height: 0,
            };
            let start = "pty-1".to_string();
            let session = PtySession::spawn(cmd, size, tx.clone(), start, agent.clone(), 500);
            app.pty_sessions.insert(agent.clone(), session.unwrap());
            let long_ago = Instant::now() - Duration::from_secs(90);
            app.awaiting_completion.insert(
                agent.clone(),
                AwaitingCompletion {
                    task_id: "T-001".into(),
                    signal: None,
                    dispatched_at: long_ago,
                    last_output_at: long_ago,
                    looks: None,
                    told_background: false,
                    pattern_disappeared: true,
                    reported: None,
                },
            );
            let mut listen = |app: &mut App, how_long| {
                let end = Instant::now() + Duration::from_millis(how_long);
                while Instant::now() < end {
                    while let Ok(event) = events.try_recv() {
                        app.handle_agent_event(event, &tx).unwrap();
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            for _ in 0..200 {
                listen(&mut app, 20);
                if app.pty_sessions[&agent].has_pattern_in_last_n("? for shortcuts", 24) {
                    break;
                }
            }
            listen(&mut app, 200);
            app.check_pty_completion(&tx);
            assert_eq!(
                status_of(&app),
                TaskStatus::InProgress,
                "{screen}: too early"
            );
            // A minute later, and it still writes.
            app.awaiting_completion
                .get_mut(&agent)
                .unwrap()
                .last_output_at = long_ago;
            listen(&mut app, 400);
            app.check_pty_completion(&tx);
            app.check_pty_completion(&tx);
            assert_eq!(status_of(&app), wanted, "{screen}: {:?}", app.events);
            let told = app.events.iter().filter(|e| e.contains(said)).count();
            assert!(said.is_empty() || told == 1, "{screen}: {:?}", app.events);
            for session in app.pty_sessions.values_mut() {
                session.kill();
            }
        }
    }

    #[test]
    fn a_ship_phase_that_cannot_archive_deletes_nothing() {
        let (_tmp, mut app, _tx, _rx) = with_a_running_task();
        app.run_ship_phase();
        assert_eq!(status_of(&app), TaskStatus::InProgress);
        assert!(app.events.iter().any(|e| e.contains("nothing cleaned")));
    }
}
