pub mod drift;
pub mod openai;
pub mod project_env;
pub mod rule_based;
pub(crate) mod spec;

use crate::core::task::{AgentType, Task};

/// The pluggable "brain" trait for Forge's intelligent decisions.
///
/// Brain 1 (Deterministic Engine) handles 80% of work: state management,
/// file locking, event logging, git ops — all in Rust, zero tokens.
///
/// Brain 2 (ForgeBrain) handles the 20% that requires reasoning:
/// plan decomposition, task assignment, drift detection, knowledge routing.
///
/// Implementations:
/// - RuleBasedBrain: heuristics only, no LLM (free tier)
/// - OpenAIBrain: OpenAI API, every model on `/v1/chat/completions` (default: [`openai::DEFAULT_MODEL`])
/// - ClaudeOpusBrain: Claude API (future)
/// - GeminiBrain: Gemini API (future)
/// - LocalBrain: fine-tuned local model (future)
pub trait ForgeBrain {
    /// Decompose a specification into tasks.
    /// `start_id` is the number for the first task (e.g. 1 → T-001, 14 → T-014).
    fn decompose_plan(
        &self,
        spec: &str,
        available_tools: &[AgentType],
        start_id: u32,
    ) -> anyhow::Result<Vec<Task>>;

    /// Whether the same spec always gives tasks with the same titles, so that a new plan can be
    /// compared with the tasks that are there.
    fn repeats_itself(&self) -> bool {
        false
    }

    /// Decide which agent should handle a task
    fn assign_task(&self, task: &Task, available_tools: &[AgentType]) -> anyhow::Result<AgentType>;

    /// Compare the completed ones of `tasks` with the vision. What was not measured has no score.
    fn evaluate_drift(&self, tasks: &[Task], vision: &str) -> anyhow::Result<DriftScore>;

    /// Classify content for knowledge routing
    fn route_knowledge(&self, content: &str) -> anyhow::Result<KnowledgeCategory>;
}

#[derive(Debug, Clone)]
pub struct DriftScore {
    /// 0.0 = perfect alignment, 1.0 = total drift, `None` = not measured, never "no drift".
    pub score: Option<f32>,
    pub explanation: String,
    /// The tasks that do not match, where the brain can name them.
    pub off_spec: Vec<OffSpecTask>,
    /// How many tasks the score is about; 0 when nothing was measured.
    pub judged: usize,
}

impl DriftScore {
    pub fn not_measured(why: impl std::fmt::Display) -> Self {
        DriftScore {
            score: None,
            // The words of a model can end with a full stop of their own.
            explanation: format!("Not measured: {}.", why.to_string().trim_end_matches('.')),
            off_spec: Vec::new(),
            judged: 0,
        }
    }
}

/// A completed task that SPEC.md does not speak of.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct OffSpecTask {
    pub id: String,
    pub title: String,
    /// The words of the task that are not in the spec.
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum KnowledgeCategory {
    Research,
    Decision,
    Learning,
    Pattern,
    Unknown,
}

impl KnowledgeCategory {
    pub fn directory_name(&self) -> &str {
        match self {
            KnowledgeCategory::Research => "research",
            KnowledgeCategory::Decision => "decisions",
            KnowledgeCategory::Learning => "learnings",
            KnowledgeCategory::Pattern => "patterns",
            KnowledgeCategory::Unknown => "uncategorized",
        }
    }
}
