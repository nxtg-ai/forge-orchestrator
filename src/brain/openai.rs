use super::{DriftScore, ForgeBrain, KnowledgeCategory};
use crate::core::task::{AgentType, Task};
use serde::{Deserialize, Serialize};

/// OpenAI-powered brain — uses GPT-4o, o3, o4-mini, or future models.
///
/// Requires OPENAI_API_KEY environment variable (loaded from .env or shell).
///
/// This brain delegates intelligent decisions to OpenAI's API:
/// - Plan decomposition with structured output
/// - Smart task assignment based on task complexity analysis
/// - Vision drift detection via reasoning
/// - Knowledge classification
///
/// Configuration:
///   forge config set brain openai
///   forge config set brain.model gpt-4.1  # or gpt-5, gpt-5-mini, gpt-5.3-codex
pub struct OpenAIBrain {
    model: String,
    api_key: Option<String>,
}

#[derive(Serialize)]
struct ChatMessage {
    role: String,
    content: String,
}

#[derive(Serialize)]
struct ChatRequest {
    model: String,
    messages: Vec<ChatMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    /// For reasoning models (gpt-5, o3, o4): controls reasoning token budget.
    /// Chat Completions API uses top-level string, NOT nested object.
    /// gpt-5: "minimal", "low", "medium" (default), "high"
    /// gpt-5.1+: "none", "low", "medium", "high"
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<String>,
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<ChatChoice>,
}

#[derive(Deserialize)]
struct ChatChoice {
    message: ChatMessageResponse,
}

#[derive(Deserialize)]
struct ChatMessageResponse {
    content: Option<String>,
}

impl OpenAIBrain {
    /// `api_key` is what [`super::project_env::openai_key`] found.
    pub fn new(model: impl Into<String>, api_key: Option<String>) -> Self {
        Self {
            model: model.into(),
            api_key,
        }
    }

    fn get_api_key(&self) -> anyhow::Result<String> {
        self.api_key.clone().ok_or_else(|| {
            anyhow::anyhow!("OPENAI_API_KEY not set. Add it to .env or export it in your shell.")
        })
    }

    /// Reasoning models (gpt-5*, o3*, o4*) don't support custom temperature.
    fn is_reasoning_model(&self) -> bool {
        self.model.starts_with("gpt-5")
            || self.model.starts_with("o3")
            || self.model.starts_with("o4")
    }

    /// The blocking client must not be made on a thread that runs async code, and `main` is one.
    fn chat(&self, system: &str, user: &str, temperature: f32) -> anyhow::Result<String> {
        std::thread::scope(|scope| {
            scope
                .spawn(|| self.chat_blocking(system, user, temperature))
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("the request to OpenAI stopped")))
        })
    }

    fn chat_blocking(&self, system: &str, user: &str, temperature: f32) -> anyhow::Result<String> {
        let api_key = self.get_api_key()?;
        let is_reasoning = self.is_reasoning_model();

        let request = ChatRequest {
            model: self.model.clone(),
            messages: vec![
                ChatMessage {
                    role: "system".into(),
                    content: system.into(),
                },
                ChatMessage {
                    role: "user".into(),
                    content: user.into(),
                },
            ],
            temperature: if is_reasoning {
                None
            } else {
                Some(temperature)
            },
            // For reasoning models, minimize reasoning to get fast structured output.
            // Plan decomposition needs JSON generation, not deep thinking.
            // gpt-5 supports "minimal" as lowest; gpt-5.1+ supports "none".
            reasoning_effort: if is_reasoning {
                Some("minimal".into())
            } else {
                None
            },
        };

        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(120))
            .build()?;
        let response = client
            .post("https://api.openai.com/v1/chat/completions")
            .header("Authorization", format!("Bearer {api_key}"))
            .json(&request)
            .send()?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().unwrap_or_default();
            return Err(anyhow::anyhow!(
                "OpenAI API error ({status}{})",
                error_code(&body)
            ));
        }

        let chat_response: ChatResponse = response.json()?;
        let content = chat_response
            .choices
            .first()
            .and_then(|c| c.message.content.clone())
            .unwrap_or_default();

        Ok(content)
    }

    fn has_api_key(&self) -> bool {
        self.api_key.is_some()
    }
}

impl ForgeBrain for OpenAIBrain {
    fn decompose_plan(
        &self,
        spec: &str,
        available_tools: &[AgentType],
        start_id: u32,
    ) -> anyhow::Result<Vec<Task>> {
        if !self.has_api_key() {
            let fallback = super::rule_based::RuleBasedBrain;
            return fallback.decompose_plan(spec, available_tools, start_id);
        }

        let tools_str = available_tools
            .iter()
            .map(|t| t.to_string())
            .collect::<Vec<_>>()
            .join(", ");

        let system = "You are Forge Orchestrator's planning brain. Given a project specification, \
            decompose it into discrete, actionable tasks. Each task should be a clear unit of work \
            that one AI agent can complete independently.\n\n\
            Output ONLY a JSON array of objects with these fields:\n\
            - \"title\": short task title (3-8 words)\n\
            - \"description\": detailed description of what to implement\n\
            - \"agent\": which AI tool should do this (choose from the available tools)\n\
            - \"task_type\": one of: \"design\", \"implement\", \"review\", \"test\", \"document\"\n\
            - \"depends_on\": array of task indices (0-based) this depends on, or empty array\n\
            - \"acceptance_criteria\": array of testable acceptance criteria strings\n\
            - \"locked_files\": array of file paths this task will modify\n\n\
            Task type guidelines:\n\
            - \"design\": architecture, planning, API design, schema design, system design\n\
            - \"implement\": coding, building features, refactoring, bug fixes\n\
            - \"review\": code review, security audit, performance analysis\n\
            - \"test\": writing tests, test infrastructure, coverage improvement\n\
            - \"document\": documentation, READMEs, API docs, comments\n\n\
            Important rules:\n\
            - Assign architecture/design/review tasks to claude\n\
            - Assign implementation/coding tasks to codex (if available, else claude)\n\
            - Assign testing/documentation tasks to gemini (if available, else claude)\n\
            - Keep tasks small enough for one focused session\n\
            - Use dependencies to enforce ordering where needed\n\
            - Output raw JSON only, no markdown fences\n\n\
            The input may include both a spec AND an existing codebase inventory.\n\
            If a codebase inventory is provided:\n\
            - Do NOT create tasks for features/modules that already exist in the codebase\n\
            - Focus on gaps: what is in the spec but NOT in the codebase\n\
            - Create \"review\" tasks for existing code that may need updates\n\
            - Create \"test\" tasks for existing code that lacks tests\n\
            - If the codebase already covers the full spec, output fewer or zero tasks";

        let user = format!("Available AI tools: {tools_str}\n\nProject specification:\n\n{spec}");

        let response = self.chat(system, &user, 0.3)?;

        // Parse the JSON response
        let parsed: Vec<serde_json::Value> = serde_json::from_str(response.trim())
            .or_else(|_| {
                // Try extracting JSON from markdown code fences
                let stripped = response
                    .trim()
                    .strip_prefix("```json")
                    .or_else(|| response.trim().strip_prefix("```"))
                    .unwrap_or(response.trim())
                    .strip_suffix("```")
                    .unwrap_or(response.trim());
                serde_json::from_str(stripped)
            })
            .map_err(|e| {
                anyhow::anyhow!(
                    "Failed to parse OpenAI response as JSON: {e}\nResponse: {}",
                    &response[..response.len().min(500)]
                )
            })?;

        let mut tasks = Vec::new();
        for (i, item) in parsed.iter().enumerate() {
            let id = format!("T-{:03}", start_id + i as u32);
            let title = item["title"].as_str().unwrap_or("Untitled").to_string();
            let description = item["description"].as_str().unwrap_or(&title).to_string();

            let agent_str = item["agent"].as_str().unwrap_or("claude");
            let agent: AgentType = agent_str.parse().unwrap_or(AgentType::Claude);

            let depends_on: Vec<String> = item["depends_on"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_u64())
                        .map(|idx| format!("T-{:03}", start_id + idx as u32))
                        .collect()
                })
                .unwrap_or_default();

            let acceptance_criteria: Vec<String> = item["acceptance_criteria"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();

            let locked_files: Vec<String> = item["locked_files"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();

            let task_type = item["task_type"]
                .as_str()
                .map(|s| s.to_lowercase())
                .filter(|s| {
                    ["design", "implement", "review", "test", "document"].contains(&s.as_str())
                });

            let mut task = Task::new(&id, &title, &description);
            task.assigned_to = Some(agent);
            task.task_type = task_type;
            task.depends_on = depends_on;
            task.acceptance_criteria = acceptance_criteria;
            task.locked_files = locked_files;

            tasks.push(task);
        }

        if tasks.is_empty() {
            let fallback = super::rule_based::RuleBasedBrain;
            return fallback.decompose_plan(spec, available_tools, start_id);
        }

        Ok(tasks)
    }

    /// Without a key the default brain makes the plan.
    fn repeats_itself(&self) -> bool {
        self.api_key.is_none()
    }

    fn assign_task(&self, task: &Task, available_tools: &[AgentType]) -> anyhow::Result<AgentType> {
        if !self.has_api_key() {
            let fallback = super::rule_based::RuleBasedBrain;
            return fallback.assign_task(task, available_tools);
        }

        let tools_str = available_tools
            .iter()
            .map(|t| t.to_string())
            .collect::<Vec<_>>()
            .join(", ");

        let system = "You are a task assignment brain. Given a task description and available AI tools, \
            pick the best tool. Output ONLY the tool name (one word: claude, codex, or gemini).\n\
            Guidelines:\n\
            - claude: best for architecture, design, review, complex reasoning\n\
            - codex: best for implementation, coding, refactoring, fast code generation\n\
            - gemini: best for testing, documentation, structured output";

        let user = format!(
            "Available tools: {tools_str}\n\nTask: {} — {}\n\nBest tool:",
            task.title, task.description
        );

        let response = self.chat(system, &user, 0.1)?;
        let tool_name = response.trim().to_lowercase();

        tool_name.parse().or_else(|_| {
            // If parsing fails, fall back to rule-based
            let fallback = super::rule_based::RuleBasedBrain;
            fallback.assign_task(task, available_tools)
        })
    }

    fn evaluate_drift(&self, tasks: &[Task], vision: &str) -> anyhow::Result<DriftScore> {
        if !self.has_api_key() {
            let fallback = super::rule_based::RuleBasedBrain;
            return fallback.evaluate_drift(tasks, vision);
        }
        let (vision, done) = match super::drift::basis(tasks, vision) {
            Ok(basis) => basis,
            Err(not_measured) => return Ok(not_measured),
        };
        let completed: Vec<String> = done
            .iter()
            .map(|t| format!("- {}: {}", t.id, t.title))
            .collect();

        let system = "You are a project governance brain. Evaluate whether completed work aligns \
            with the project vision. Output JSON with two fields:\n\
            - \"score\": float 0.0 to 1.0 (0 = perfectly aligned, 1 = completely off track), \
            or null when the vision or the work says too little to judge\n\
            - \"explanation\": brief explanation of the alignment status\n\n\
            Output raw JSON only, no markdown fences.";

        let user = format!(
            "PROJECT VISION:\n{vision}\n\nCOMPLETED WORK:\n{}",
            completed.join("\n")
        );

        let answer = self.chat(system, &user, 0.2)?;
        Ok(read_drift_answer(&answer, done.len()))
    }

    fn route_knowledge(&self, content: &str) -> anyhow::Result<KnowledgeCategory> {
        if !self.has_api_key() {
            let fallback = super::rule_based::RuleBasedBrain;
            return fallback.route_knowledge(content);
        }

        let system = "Classify this content into exactly one category. Output ONLY the category name:\n\
            - research: findings, discoveries, external information\n\
            - decision: choices made, architectural decisions, ADRs\n\
            - learning: lessons learned, mistakes, debugging insights\n\
            - pattern: best practices, conventions, reusable approaches";

        let response = self.chat(system, content, 0.1)?;
        let category = response.trim().to_lowercase();

        Ok(match category.as_str() {
            "research" => KnowledgeCategory::Research,
            "decision" | "decisions" => KnowledgeCategory::Decision,
            "learning" | "learnings" => KnowledgeCategory::Learning,
            "pattern" | "patterns" => KnowledgeCategory::Pattern,
            _ => {
                // Fall back to rule-based if LLM gives unexpected output
                let fallback = super::rule_based::RuleBasedBrain;
                fallback.route_knowledge(content)?
            }
        })
    }
}

/// The code of an API error, like ", insufficient_quota". Its message can show part of the key, so
/// it stays out.
fn error_code(body: &str) -> String {
    let body: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    ["code", "type"]
        .iter()
        .filter_map(|name| body["error"][name].as_str())
        .find(|code| {
            (1..=60).contains(&code.len())
                && code.chars().all(|c| c.is_ascii_lowercase() || c == '_')
        })
        .map(|code| format!(", {code}"))
        .unwrap_or_default()
}

/// The model's answer about `asked` tasks as a score. An answer that cannot be read is not a score of 0.
fn read_drift_answer(response: &str, asked: usize) -> DriftScore {
    let answer = response.trim();
    let bare = answer
        .strip_prefix("```json")
        .or_else(|| answer.strip_prefix("```"))
        .unwrap_or(answer);
    let bare = bare.strip_suffix("```").unwrap_or(bare);
    let parsed: serde_json::Value = serde_json::from_str(bare).unwrap_or_default();
    match parsed["score"].as_f64() {
        Some(score) if (0.0..=1.0).contains(&score) => DriftScore {
            score: Some(score as f32),
            explanation: parsed["explanation"]
                .as_str()
                .unwrap_or("The model gave no explanation")
                .to_string(),
            off_spec: Vec::new(),
            judged: asked,
        },
        None if parsed["score"].is_null() && parsed["explanation"].is_string() => {
            DriftScore::not_measured(format!(
                "the model could not judge it: {}",
                parsed["explanation"].as_str().unwrap_or_default()
            ))
        }
        _ => DriftScore::not_measured(format!(
            "the model's answer has no score from 0 to 1: {:?}",
            answer.chars().take(200).collect::<String>()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_openai_brain_fallback_without_key() {
        // Without API key, should fall back to rule-based
        let brain = OpenAIBrain {
            model: "gpt-4o".into(),
            api_key: None,
        };
        let spec = "## Auth\n## Database\n";
        let tasks = brain.decompose_plan(spec, &[AgentType::Claude], 1).unwrap();
        assert_eq!(tasks.len(), 2);
    }

    #[test]
    fn test_openai_brain_model_config() {
        let brain = OpenAIBrain::new("o3", None);
        assert_eq!(brain.model, "o3");
    }

    #[test]
    fn drift_without_a_key_is_measured_by_words() {
        let brain = OpenAIBrain {
            model: "gpt-4o".into(),
            api_key: None,
        };
        let mut task = Task::new("T-001", "Bitcoin wallet", "");
        task.status = crate::core::task::TaskStatus::Completed;
        let spec = "Keep a todo list with entries, a title, a due date, search and CSV export.";
        let drift = brain.evaluate_drift(&[task], spec).unwrap();
        assert_eq!(drift.score, Some(1.0), "{}", drift.explanation);
        assert_eq!(drift.off_spec[0].id, "T-001");
    }

    #[test]
    fn an_api_error_says_its_code_and_nothing_of_the_key() {
        let body = |code: &str| {
            format!(
                r#"{{"error": {{"message": "Incorrect API key: sk-ab***yz", "type": "bad", "code": {code}}}}}"#
            )
        };
        assert_eq!(
            error_code(&body(r#""invalid_api_key""#)),
            ", invalid_api_key"
        );
        assert_eq!(error_code(&body("null")), ", bad");
        assert_eq!(error_code(&body(r#""sk-ab***yz""#)), ", bad");
        assert_eq!(error_code("<html>"), "");
    }

    #[test]
    fn an_answer_that_cannot_be_read_is_not_a_score() {
        let read = |answer: &str| read_drift_answer(answer, 3);
        let good = read("```json\n{\"score\": 0.4, \"explanation\": \"half\"}\n```");
        assert_eq!((good.score, good.explanation.as_str()), (Some(0.4), "half"));
        assert_eq!(good.judged, 3);
        assert_eq!(read(r#"{"score": 0}"#).score, Some(0.0));
        let unsure = read(r#"{"score": null, "explanation": "no vision"}"#);
        assert_eq!(unsure.score, None);
        assert!(unsure.explanation.contains("no vision"));

        // The long one has a character of three bytes on the old cut at byte 200.
        let long = format!("{}{}", "x".repeat(199), "€".repeat(9));
        for bad in [
            "",
            "I cannot say.",
            r#"{"score": "low"}"#,
            r#"{"score": 7}"#,
            r#"{"explanation": "fine"}"#,
            long.as_str(),
        ] {
            let drift = read(bad);
            assert_eq!((drift.score, drift.judged), (None, 0), "{bad}");
            assert!(drift.explanation.starts_with("Not measured"), "{bad}");
        }
    }

    #[test]
    fn test_knowledge_routing_without_key() {
        let brain = OpenAIBrain {
            model: "gpt-4o".into(),
            api_key: None,
        };
        // Should fall back to rule-based
        let cat = brain
            .route_knowledge("Research finding: Rust is fast")
            .unwrap();
        assert_eq!(cat, KnowledgeCategory::Research);
    }

    #[test]
    fn test_openai_fallback_respects_start_id() {
        let brain = OpenAIBrain {
            model: "gpt-4o".into(),
            api_key: None,
        };
        let spec = "## Caching\n## Monitoring\n";
        let tasks = brain.decompose_plan(spec, &[AgentType::Claude], 7).unwrap();
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].id, "T-007");
        assert_eq!(tasks[1].id, "T-008");
    }
}
