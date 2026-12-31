use super::{DriftScore, ForgeBrain, KnowledgeCategory};
use crate::core::task::{AgentType, Task};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// The model when the settings name none. OpenAI names it as the follower of gpt-4.1 and gpt-4o.
pub const DEFAULT_MODEL: &str = "gpt-6-luna";

/// The stronger choice, for the texts.
pub const STRONGER_MODEL: &str = "gpt-6.2-sol";

/// The models that OpenAI has said it switches off, with the day, and those that forge has named up to
/// v1.11.0 (<https://developers.openai.com/api/docs/deprecations>, read on 2026-12-30). It is there to warn
/// in time; a model that is gone is known by OpenAI's answer, whatever its name.
const ENDS: [(&str, &str); 10] = [
    ("gpt-4.1", "2027-01-14"),
    ("gpt-4.1-mini", "2027-01-14"),
    ("gpt-4o", "2027-01-14"),
    ("gpt-4o-mini", "2027-01-14"),
    ("gpt-5", "2026-12-11"),
    ("gpt-5-mini", "2026-12-11"),
    ("gpt-5.1", "2027-04-01"),
    ("gpt-5.4-nano", "2027-04-01"),
    ("o3", "2026-12-11"),
    ("o4-mini", "2026-10-23"),
];

/// For a model with an announced end: whether that day has come by `today` (`2026-12-30`), and a sentence
/// for the user.
pub fn end_of(model: &str, today: &str) -> Option<(bool, String)> {
    // `gpt-4.1-2025-04-14` is one version of gpt-4.1; `gpt-5.1-codex` is another model.
    let is = |name: &str| {
        let rest = model.strip_prefix(name);
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with("-20"))
    };
    let (_, day) = ENDS.iter().find(|(name, _)| is(name))?;
    let gone = *day <= today;
    let when = if gone { "switched off" } else { "switches off" };
    Some((
        gone,
        format!(
            "OpenAI {when} {model} on {day}. Choose another model: `forge config brain.model {DEFAULT_MODEL}`"
        ),
    ))
}

/// Today as [`end_of`] wants it.
pub fn today() -> String {
    chrono::Utc::now().format("%Y-%m-%d").to_string()
}

const API: &str = "https://api.openai.com/v1/chat/completions";

/// OpenAI-powered brain: every model that answers on `/v1/chat/completions`.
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
///   forge config brain openai
///   forge config brain.model gpt-6.2-sol
pub struct OpenAIBrain {
    model: String,
    api_key: Option<String>,
    /// Only the tests set another one. It is no setting: the key goes there.
    url: String,
    wait: Duration,
}

#[derive(Serialize)]
struct ChatMessage {
    role: String,
    content: String,
}

/// The model and the messages, and nothing else. Each further setting is refused by some model: the newer
/// ones take no `temperature`, gpt-4.1 takes no `reasoning_effort`, and its values differ from one to the
/// next. A list of names that decides about that is wrong with the next name.
#[derive(Serialize)]
struct ChatRequest {
    model: String,
    messages: Vec<ChatMessage>,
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
            url: API.into(),
            wait: Duration::from_secs(120),
        }
    }

    /// How long one answer may take. The models think before they answer, and a plan is a long answer. An
    /// MCP client can give up earlier than a user in front of `forge plan`, so that stays with less.
    pub fn wait(mut self, seconds: u64) -> Self {
        self.wait = Duration::from_secs(seconds);
        self
    }

    fn get_api_key(&self) -> anyhow::Result<String> {
        self.api_key.clone().ok_or_else(|| {
            anyhow::anyhow!("OPENAI_API_KEY not set. Add it to .env or export it in your shell.")
        })
    }

    /// The blocking client must not be made on a thread that runs async code, and `main` is one.
    fn chat(&self, system: &str, user: &str) -> anyhow::Result<String> {
        std::thread::scope(|scope| {
            scope
                .spawn(|| self.chat_blocking(system, user))
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("the request to OpenAI stopped")))
        })
    }

    fn chat_blocking(&self, system: &str, user: &str) -> anyhow::Result<String> {
        let api_key = self.get_api_key()?;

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
        };

        let client = reqwest::blocking::Client::builder()
            .timeout(self.wait)
            // Without a way to OpenAI the long wait is for nothing.
            .connect_timeout((self.wait / 6).min(Duration::from_secs(20)))
            .build()?;
        let response = client
            .post(&self.url)
            .header("Authorization", format!("Bearer {api_key}"))
            .json(&request)
            .send()
            .map_err(|e| self.no_answer(e))?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().unwrap_or_default();
            let code = error_code(&body);
            if status == reqwest::StatusCode::NOT_FOUND {
                return Err(self.no_such_model(&code));
            }
            return Err(anyhow::anyhow!("OpenAI API error ({status}{code})"));
        }

        let chat_response: ChatResponse = response.json().map_err(|e| self.no_answer(e))?;
        let content = chat_response
            .choices
            .first()
            .and_then(|c| c.message.content.clone())
            .unwrap_or_default();

        Ok(content)
    }

    /// Why no answer came, in words, with the cause below. There is no second try by itself: the first one
    /// can have cost money.
    fn no_answer(&self, error: reqwest::Error) -> anyhow::Error {
        if error.is_timeout() && !error.is_connect() {
            return anyhow::anyhow!(
                "the model {} did not answer within {} seconds. Try it again, or split a long spec",
                self.model,
                self.wait.as_secs()
            );
        }
        let first: &dyn std::error::Error = &error;
        let below: Vec<&dyn std::error::Error> =
            std::iter::successors(first.source(), |cause| cause.source()).collect();
        let what = if below.iter().any(|cause| cause.is::<serde_json::Error>()) {
            "OpenAI sent an answer that forge cannot read"
        } else if error.is_connect() {
            "forge cannot reach OpenAI"
        } else {
            "the connection to OpenAI broke before the answer came"
        };
        let causes: Vec<String> = below.iter().map(|cause| cause.to_string()).collect();
        anyhow::anyhow!(
            "{what}. Nothing was changed, so try it again\nCause: {}",
            causes.join(": ")
        )
    }

    /// Old models are switched off a few times a year, so this names the way on.
    fn no_such_model(&self, code: &str) -> anyhow::Error {
        let model = &self.model;
        let other = if model == DEFAULT_MODEL {
            STRONGER_MODEL
        } else {
            DEFAULT_MODEL
        };
        anyhow::anyhow!(
            "OpenAI has no model {model} for your key that makes plans (404{code}). It may be switched off, \
             or your key may not use it. Choose another model: `forge config brain.model {other}`"
        )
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

        let response = self.chat(system, &user)?;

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
                    response.chars().take(500).collect::<String>()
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
        // The plan has said it. One request for each task would only ask the same again. A tool that is
        // not on this computer can do nothing, so then the rule of the free brain decides.
        if let Some(agent) = &task.assigned_to {
            if available_tools.contains(agent) {
                return Ok(agent.clone());
            }
            return super::rule_based::RuleBasedBrain.assign_task(task, available_tools);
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

        let response = self.chat(system, &user)?;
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

        let answer = self.chat(system, &user)?;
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

        let response = self.chat(system, content)?;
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

/// The code of an API error, like ", insufficient_quota", and the setting it is about, like
/// ", unsupported_value: temperature". Its message can show part of the key, so it stays out.
fn error_code(body: &str) -> String {
    let body: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let plain = |name: &str| {
        let text = body["error"][name].as_str()?;
        let word = |c: char| c.is_ascii_lowercase() || c == '_';
        ((1..=60).contains(&text.len()) && text.chars().all(word)).then_some(text)
    };
    let code = plain("code").or_else(|| plain("type"));
    let about = plain("param").filter(|param| *param != "model");
    match (code, about) {
        (Some(code), Some(about)) => format!(", {code}: {about}"),
        (Some(word), None) | (None, Some(word)) => format!(", {word}"),
        (None, None) => String::new(),
    }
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
        let brain = OpenAIBrain::new(DEFAULT_MODEL, None);
        let spec = "## Auth\n## Database\n";
        let tasks = brain.decompose_plan(spec, &[AgentType::Claude], 1).unwrap();
        assert_eq!(tasks.len(), 2);
    }

    #[test]
    fn test_openai_brain_model_config() {
        let brain = OpenAIBrain::new("a-model", None);
        assert_eq!(brain.model, "a-model");
        assert!(brain.url.starts_with("https://api.openai.com/"));
    }

    #[test]
    fn drift_without_a_key_is_measured_by_words() {
        let brain = OpenAIBrain::new(DEFAULT_MODEL, None);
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
        let about = |param: &str| {
            let body = r#"{"error": {"code": "unsupported_value", "param": "#;
            error_code(&format!(r#"{body}"{param}"}}}}"#))
        };
        assert_eq!(about("temperature"), ", unsupported_value: temperature");
        assert_eq!(about("model"), ", unsupported_value");
        assert_eq!(about("sk-ab***yz"), ", unsupported_value");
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
        let stop = read(r#"{"score": null, "explanation": "It says too little."}"#);
        assert!(
            stop.explanation.ends_with("says too little."),
            "{}",
            stop.explanation
        );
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
        let brain = OpenAIBrain::new(DEFAULT_MODEL, None);
        // Should fall back to rule-based
        let cat = brain
            .route_knowledge("Research finding: Rust is fast")
            .unwrap();
        assert_eq!(cat, KnowledgeCategory::Research);
    }

    #[test]
    fn test_openai_fallback_respects_start_id() {
        let brain = OpenAIBrain::new(DEFAULT_MODEL, None);
        let spec = "## Caching\n## Monitoring\n";
        let tasks = brain.decompose_plan(spec, &[AgentType::Claude], 7).unwrap();
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].id, "T-007");
        assert_eq!(tasks[1].id, "T-008");
    }

    /// A stand-in for OpenAI: gives the answers in turn and hands back what it was asked. Like the models it
    /// refuses a setting that it does not know, and here that is each one besides the model and the messages.
    fn stand_in(answers: Vec<(u16, String)>) -> (OpenAIBrain, Asked) {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        let asked = std::thread::spawn(move || {
            let mut asked = Vec::new();
            for (status, answer) in answers {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
                let known = |name: &&String| *name != "model" && *name != "messages";
                let (status, answer) = match body.as_object().unwrap().keys().find(known) {
                    Some(name) => (
                        400,
                        format!(r#"{{"error":{{"code":"unsupported_value","param":"{name}"}}}}"#),
                    ),
                    None => (status, answer),
                };
                write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                     connection: close\r\n\r\n{answer}",
                    answer.len()
                )
                .unwrap();
                asked.push(body);
            }
            asked
        });
        let mut brain = OpenAIBrain::new("a-model-of-2030", Some("no-key".into()));
        brain.url = url;
        (brain, asked)
    }

    type Asked = std::thread::JoinHandle<Vec<serde_json::Value>>;

    fn says(text: &str) -> (u16, String) {
        let answer = serde_json::json!({"choices": [{"message": {"content": text}}]});
        (200, answer.to_string())
    }

    #[test]
    fn a_plan_is_one_request_with_the_model_and_the_messages_alone() {
        let plan = r#"[{"title": "Login", "description": "d", "agent": "codex", "depends_on": []},
                       {"title": "Cart", "description": "d", "agent": "gemini", "depends_on": [0]}]"#;
        let (brain, asked) = stand_in(vec![says(plan), says("codex")]);
        let tools = [AgentType::Claude, AgentType::Codex];
        let tasks = brain
            .decompose_plan("## Login\n## Cart\n", &tools, 1)
            .unwrap();
        assert_eq!(tasks.len(), 2);
        // The plan has given Login to codex. It gives Cart to a tool that is not on this computer.
        let agent = |at: usize, tools: &[AgentType]| brain.assign_task(&tasks[at], tools).unwrap();
        assert_eq!(agent(0, &tools), AgentType::Codex);
        assert!(tools.contains(&agent(1, &tools)));
        assert_eq!(agent(1, &[AgentType::Any]), AgentType::Any);
        // A task without an agent is asked about, as before.
        let free = Task::new("T-009", "Cart", "");
        assert_eq!(brain.assign_task(&free, &tools).unwrap(), AgentType::Codex);
        let asked = asked.join().unwrap();
        assert_eq!(asked.len(), 2);
        for request in &asked {
            assert_eq!(request["model"], "a-model-of-2030");
            assert_eq!(request.as_object().unwrap().len(), 2, "{request}");
        }
        assert!(
            asked[1]["messages"][1]["content"]
                .as_str()
                .unwrap()
                .contains("Cart")
        );
    }

    #[test]
    fn the_other_requests_carry_no_setting_either() {
        let (brain, asked) = stand_in(vec![says("pattern"), says(r#"{"score": 0.2}"#)]);
        assert_eq!(
            brain.route_knowledge("x").unwrap(),
            KnowledgeCategory::Pattern
        );
        let mut task = Task::new("T-001", "Bitcoin wallet", "");
        task.status = crate::core::task::TaskStatus::Completed;
        let spec = "Keep a todo list with entries, a title, a due date, search and CSV export.";
        assert_eq!(
            brain.evaluate_drift(&[task], spec).unwrap().score,
            Some(0.2)
        );
        assert_eq!(asked.join().unwrap().len(), 2);
    }

    #[test]
    fn a_model_that_is_gone_names_the_way_on() {
        let gone =
            r#"{"error": {"message": "sk-ab***yz", "code": "model_not_found", "param": "model"}}"#;
        let ask = |model: &str| {
            let (mut brain, _asked) = stand_in(vec![(404, gone.into())]);
            brain.model = model.into();
            let error = brain.decompose_plan("## A\n", &[AgentType::Claude], 1);
            error.unwrap_err().to_string()
        };
        let said = ask("gpt-5");
        assert!(
            said.contains("no model gpt-5 ") && said.contains("model_not_found"),
            "{said}"
        );
        assert!(
            said.contains("forge config brain.model gpt-6-luna"),
            "{said}"
        );
        assert!(!said.contains("sk-ab"), "{said}");
        assert!(ask(DEFAULT_MODEL).contains(&format!("brain.model {STRONGER_MODEL}")));

        // Another refusal is not about the model.
        let refused = r#"{"error": {"code": "unsupported_value", "param": "messages"}}"#;
        let (brain, _asked) = stand_in(vec![(400, refused.into())]);
        let said = brain
            .decompose_plan("## A\n", &[AgentType::Claude], 1)
            .unwrap_err();
        let said = said.to_string();
        assert!(said.contains("unsupported_value: messages"), "{said}");
        assert!(!said.contains("brain.model"), "{said}");
    }

    #[test]
    fn a_model_that_takes_too_long_is_given_up_with_a_sentence() {
        // It takes the request and never answers.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut brain = OpenAIBrain::new("slow", Some("no-key".into()));
        assert_eq!(brain.wait.as_secs(), 120);
        brain = brain.wait(1);
        brain.url = format!("http://{}/", listener.local_addr().unwrap());
        let said = brain.route_knowledge("x").unwrap_err().to_string();
        assert!(
            said.contains("slow did not answer within 1 seconds"),
            "{said}"
        );
    }

    #[test]
    fn a_connection_that_breaks_is_said_in_words_with_the_cause_below() {
        use std::io::{Read, Write};
        // What it sends before it hangs up: nothing, half an answer, a whole one that is no JSON.
        let half = "HTTP/1.1 200 OK\r\ncontent-length: 900\r\n\r\n{\"choices\": [";
        let page = "HTTP/1.1 200 OK\r\ncontent-length: 6\r\n\r\n<html>";
        for (sends, what) in [
            ("", "broke before the answer came"),
            (half, "broke before the answer came"),
            (page, "sent an answer that forge cannot read"),
        ] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let mut brain = OpenAIBrain::new("cut", Some("no-key".into()));
            brain.url = format!("http://{}/", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut seen = Vec::new();
                while !seen.ends_with(b"}") {
                    let mut part = [0; 4096];
                    let read = stream.read(&mut part).unwrap();
                    seen.extend_from_slice(&part[..read]);
                }
                stream.write_all(sends.as_bytes()).unwrap();
            });
            let plan = brain.decompose_plan("## A\n", &[AgentType::Claude], 1);
            let said = plan.unwrap_err().to_string();
            assert!(
                said.contains(what) && said.contains("try it again"),
                "{said}"
            );
            let cause = said.split_once("\nCause: ").map(|(_, cause)| cause);
            assert!(cause.is_some_and(|cause| !cause.is_empty()), "{said}");
            assert!(!said.contains("http://"), "{said}");
            // It asked once: nobody listens for a second time.
            server.join().unwrap();
        }
        // A port that was free a moment ago can become that of the caller itself, so more than one try.
        let mut brain = OpenAIBrain::new("cut", Some("no-key".into()));
        let mut said = (0..5).map(|_| {
            let nobody = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            brain.url = format!("http://{}/", nobody.local_addr().unwrap());
            drop(nobody);
            brain.route_knowledge("x").unwrap_err().to_string()
        });
        assert!(said.any(|said| said.contains("cannot reach OpenAI")));
        // An address for examples: nobody answers there, or the network says at once that it is none.
        let mut brain = brain.wait(6);
        brain.url = "http://192.0.2.1/".into();
        let said = brain.route_knowledge("x").unwrap_err().to_string();
        assert!(said.contains("cannot reach OpenAI"), "{said}");
    }

    #[test]
    fn an_answer_that_is_no_plan_is_shown_up_to_a_whole_letter() {
        let long = format!("{}{}", "x".repeat(499), "é".repeat(9));
        let (brain, _asked) = stand_in(vec![says(&long)]);
        let said = brain
            .decompose_plan("## A\n", &[AgentType::Claude], 1)
            .unwrap_err();
        assert!(said.to_string().ends_with("xé"), "{said}");
    }

    #[test]
    fn a_model_with_an_announced_end_says_so_before_it() {
        let end = |model, today| end_of(model, today);
        let (gone, said) = end("gpt-4.1", "2027-01-13").unwrap();
        assert!(
            !gone && said.contains("switches off gpt-4.1 on 2027-01-14"),
            "{said}"
        );
        assert!(said.contains(&format!("forge config brain.model {DEFAULT_MODEL}")));
        let (gone, said) = end("gpt-4.1-2025-04-14", "2027-01-14").unwrap();
        assert!(
            gone && said.contains("switched off gpt-4.1-2025-04-14"),
            "{said}"
        );
        assert!(end("gpt-5", "2026-12-30").unwrap().0);
        assert!(!end("gpt-5.1", "2026-12-30").unwrap().0);
        for model in [
            DEFAULT_MODEL,
            STRONGER_MODEL,
            "gpt-5.1-codex",
            "gpt-5.6-sol",
            "o3-pro",
        ] {
            assert_eq!(end(model, "2027-12-31"), None, "{model}");
        }
    }
}
