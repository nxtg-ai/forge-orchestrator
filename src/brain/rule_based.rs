use super::drift::{stem, words};
use super::spec;
use super::{DriftScore, ForgeBrain, KnowledgeCategory};
use crate::core::task::{AgentType, Task};

/// Rule-based brain — no LLM calls, pure heuristics.
/// This is the free tier / fallback brain.
pub struct RuleBasedBrain;

/// Tasks are user-facing by default. Only tasks matching these internal/infra
/// keywords are excluded from UAT generation. This inverts the old approach
/// (whitelist of UI keywords) which missed entire categories like games,
/// CLIs, APIs, etc.
const NON_USER_FACING_KEYWORDS: &[&str] = &[
    "refactor",
    "ci",
    "pipeline",
    "migration",
    "schema",
    "infrastructure",
    "devops",
    "dockerfile",
    "linter",
    "formatter",
    "dependency",
    "upgrade",
    "internal",
    "scaffolding",
    "boilerplate",
    "config",
    "tooling",
];

/// Returns true if the task is user-facing (should get UAT).
/// Default: true. Only returns false for clearly internal/infra tasks.
pub fn is_user_facing(title: &str, description: &str) -> bool {
    let text = format!("{} {}", title.to_lowercase(), description.to_lowercase());
    !NON_USER_FACING_KEYWORDS
        .iter()
        .any(|kw| contains_word(&text, kw))
}

/// Check if `text` contains `word` as a whole word (bounded by non-alphanumeric or string edges).
fn contains_word(text: &str, word: &str) -> bool {
    for (i, _) in text.match_indices(word) {
        let before_ok = i == 0 || !text.as_bytes()[i - 1].is_ascii_alphanumeric();
        let after = i + word.len();
        let after_ok = after >= text.len() || !text.as_bytes()[after].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
    }
    false
}

/// Generate human-testable acceptance criteria from task title and existing criteria.
pub fn generate_uat_criteria(title: &str, acceptance_criteria: &[String]) -> Vec<String> {
    let title_lower = title.to_lowercase();
    let mut criteria = Vec::new();

    // Keyword-driven human-testable criteria (word-boundary matching)
    if contains_word(&title_lower, "navigation") || contains_word(&title_lower, "menu") {
        criteria.push("Can reach target in 3 clicks or fewer".to_string());
    }
    if contains_word(&title_lower, "button") || contains_word(&title_lower, "form") {
        criteria.push("Interactive elements respond within 200ms".to_string());
    }
    if contains_word(&title_lower, "layout") || contains_word(&title_lower, "responsive") {
        criteria.push("Layout correct at 1920x1080 and 1366x768".to_string());
    }
    if contains_word(&title_lower, "terminal") {
        criteria.push("Terminal output readable with no rendering glitches".to_string());
    }
    if contains_word(&title_lower, "accessibility") {
        criteria.push("All interactive elements are keyboard-navigable".to_string());
    }
    if contains_word(&title_lower, "animation") {
        criteria.push("Animations are smooth with no visual jank".to_string());
    }

    // Generic fallback if no specific criteria matched
    if criteria.is_empty() {
        criteria.push("Feature works as expected from user perspective".to_string());
    }

    // Append non-technical original criteria prefixed with "Verify: "
    for ac in acceptance_criteria {
        let lower = ac.to_lowercase();
        // Skip purely technical criteria
        let is_technical = lower.contains("compile")
            || lower.contains("tests pass")
            || lower.contains("test pass")
            || lower.contains("coverage")
            || lower.contains("lint")
            || lower.contains("no error");
        if !is_technical {
            criteria.push(format!("Verify: {ac}"));
        }
    }

    criteria
}

/// Classify a task's type from its title and description using keyword heuristics.
pub fn classify_task_type(title: &str, description: &str) -> Option<String> {
    let text = format!("{} {}", title.to_lowercase(), description.to_lowercase());

    if text.contains("design")
        || text.contains("architect")
        || text.contains("plan")
        || text.contains("schema")
        || text.contains("strategy")
    {
        return Some("design".into());
    }

    // Only what begins with it or ends in it is one: "Customer reviews page" is to be built.
    let words = words(title);
    let asks = |word: Option<&String>| {
        word.is_some_and(|word| {
            ["review", "audit", "analyze", "evaluate", "inspect"].contains(&word.as_str())
        })
    };
    if asks(words.first()) || asks(words.last()) || description.starts_with("Review existing ") {
        return Some("review".into());
    }

    if text.contains("test")
        || text.contains("spec")
        || text.contains("coverage")
        || text.contains("assert")
    {
        return Some("test".into());
    }

    if text.contains("document")
        || text.contains("readme")
        || text.contains("docs")
        || text.contains("api doc")
        || text.contains("comment")
    {
        return Some("document".into());
    }

    if text.contains("implement")
        || text.contains("build")
        || text.contains("create")
        || text.contains("add")
        || text.contains("fix")
        || text.contains("refactor")
        || text.contains("code")
        || text.contains("develop")
    {
        return Some("implement".into());
    }

    None
}

/// Architecture and strategy: Claude (strongest reasoning).
const DESIGN_WORDS: &[&str] = &[
    "architect",
    "architecture",
    "architectural",
    "design",
    "plan",
    "review",
    "evaluate",
    "decide",
    "strategy",
];
/// Tests and documentation: Antigravity (good at structured output).
const TEST_AND_DOC_WORDS: &[&str] = &[
    "test",
    "coverage",
    "doc",
    "document",
    "documentation",
    "readme",
];
/// Writing code: Codex (fast code generation).
const BUILD_WORDS: &[&str] = &[
    "implement",
    "implementation",
    "code",
    "build",
    "refactor",
    "create",
    "add",
    "fix",
    "develop",
];
/// Antigravity too, but only when nothing says that something is built: "Sales report" and
/// "Validate input" are features.
const CHECKING_WORDS: &[&str] = &["report", "summary", "validate", "verify", "quality"];

/// Whether the text has one of the words, in any form ("test", "tests", "testing"), but not inside
/// another word ("add" in "address").
fn has_word(text: &str, any_of: &[&str]) -> bool {
    // An "e" at the end makes another word: "plane" is no plan, and "cod" no code.
    let other = |word: &str, key: &str| {
        word.strip_suffix("es")
            .or(word.strip_suffix('e'))
            .is_some_and(|rest| rest == key && !key.ends_with(['x', 's', 'h', 'z']))
            || key.strip_suffix('e') == Some(word)
    };
    words(text).iter().any(|word| {
        any_of
            .iter()
            .any(|key| stem(word) == stem(key) && !other(word, key))
    })
}

/// Whether the source files have this feature under its own name: "User accounts" in `user_accounts.rs`
/// or `user-accounts/`. Tests, documentation and "Add …" ask for something new, also when the file they are
/// about is there; so does "Login with Google" beside `login.py`.
fn is_there_already(title: &str, files: &[String]) -> bool {
    if has_word(title, TEST_AND_DOC_WORDS) || has_word(title, BUILD_WORDS) {
        return false;
    }
    let plain = |name: &str| name.trim().to_lowercase().replace([' ', '-'], "_");
    let title = plain(title);
    files.iter().any(|file| {
        file.split(['/', '\\'])
            .any(|part| plain(part.split('.').next().unwrap_or_default()) == title)
    })
}

impl ForgeBrain for RuleBasedBrain {
    fn decompose_plan(
        &self,
        spec: &str,
        _available_tools: &[AgentType],
        start_id: u32,
    ) -> anyhow::Result<Vec<Task>> {
        // Check if codebase inventory is present
        let inventory_files = extract_inventory_files(spec);

        // One task for each heading of the spec.
        let sections = spec::sections(spec);
        let waits = spec::order(&sections)?;
        let id = |i: usize| format!("T-{:03}", start_id as usize + i);
        let mut tasks: Vec<Task> = Vec::new();
        for (i, section) in sections.into_iter().enumerate() {
            let title = section.title;
            let already_exists = is_there_already(&title, &inventory_files);
            let (desc, task_type) = if already_exists {
                // Create a review task instead of implement
                let desc = format!("Review existing implementation of: {title}");
                (desc, Some("review".into()))
            } else {
                let desc = format!("Implement: {title}");
                let task_type = classify_task_type(&title, &desc);
                (desc, task_type)
            };
            let mut task = Task::new(id(i), &title, desc);
            task.task_type = task_type;
            for name in section.files {
                // `\\` separates folders too, wherever this project is opened.
                crate::core::file_name::stays_below(&name.replace('\\', "/"))
                    .map_err(|e| anyhow::anyhow!("Files line of \"{title}\": {e}"))?;
                task.locked_files.push(name);
            }
            task.depends_on = waits[i].iter().map(|i| id(*i)).collect();
            task.acceptance_criteria = section.points;
            task.spec_text = section.text;
            tasks.push(task);
        }

        // If no headers found, create a single task
        if tasks.is_empty() {
            let mut task = Task::new(
                id(0),
                "Implement specification",
                // Without the list of source files, which changes while the spec does not.
                spec.split(spec::AFTER_SPEC)
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(500)
                    .collect::<String>(),
            );
            task.spec_text = spec::whole(spec);
            tasks.push(task);
        }

        Ok(tasks)
    }

    fn repeats_itself(&self) -> bool {
        true
    }

    fn assign_task(&self, task: &Task, available_tools: &[AgentType]) -> anyhow::Result<AgentType> {
        if available_tools.is_empty() {
            return Ok(AgentType::Any);
        }

        // The title says what the task is; the description of a planned task always begins with
        // "Implement:". Building comes last: "Add tests for login" is a task about tests.
        for text in [&task.title, &task.description] {
            for (kind, tool) in [
                (DESIGN_WORDS, AgentType::Claude),
                (TEST_AND_DOC_WORDS, AgentType::Gemini),
                (BUILD_WORDS, AgentType::Codex),
            ] {
                if has_word(text, kind) && available_tools.contains(&tool) {
                    return Ok(tool);
                }
            }
        }
        if [&task.title, &task.description]
            .iter()
            .any(|text| has_word(text, CHECKING_WORDS))
            && available_tools.contains(&AgentType::Gemini)
        {
            return Ok(AgentType::Gemini);
        }

        // Round-robin fallback: distribute by task ID number
        let task_num: usize = task.id.trim_start_matches("T-").parse().unwrap_or(0);
        let idx = task_num % available_tools.len();
        Ok(available_tools[idx].clone())
    }

    fn evaluate_drift(&self, tasks: &[Task], vision: &str) -> anyhow::Result<DriftScore> {
        Ok(super::drift::by_words(tasks, vision))
    }

    fn route_knowledge(&self, content: &str) -> anyhow::Result<KnowledgeCategory> {
        let lower = content.to_lowercase();

        // Keyword-based classification
        if lower.contains("research")
            || lower.contains("finding")
            || lower.contains("discovered")
            || lower.contains("learned that")
        {
            return Ok(KnowledgeCategory::Research);
        }

        if lower.contains("decided")
            || lower.contains("decision")
            || lower.contains("chose")
            || lower.contains("adr")
        {
            return Ok(KnowledgeCategory::Decision);
        }

        if lower.contains("lesson")
            || lower.contains("mistake")
            || lower.contains("bug")
            || lower.contains("fix")
        {
            return Ok(KnowledgeCategory::Learning);
        }

        if lower.contains("pattern")
            || lower.contains("convention")
            || lower.contains("best practice")
        {
            return Ok(KnowledgeCategory::Pattern);
        }

        Ok(KnowledgeCategory::Unknown)
    }
}

/// Extract file paths from codebase inventory section if present.
fn extract_inventory_files(spec: &str) -> Vec<String> {
    let marker = "EXISTING CODEBASE INVENTORY:";
    let Some(idx) = spec.find(marker) else {
        return Vec::new();
    };
    let inventory_section = &spec[idx..];
    inventory_section
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim().strip_prefix("- ")?;
            // Lines like "src/foo.rs (42 lines)" — extract the path part
            let path = trimmed.split(' ').next()?;
            if path.contains('.') {
                Some(path.to_string())
            } else {
                None
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_heading_that_asks_for_something_new_is_no_review_of_the_old() {
        let files = "\n\n---\n\nEXISTING CODEBASE INVENTORY:\n\n## Source Files\n\n- calc.py (3 lines)\n- tests/test_old.py (3 lines)\n- src/login.py (9 lines)\n- src/user-accounts/mod.rs (5 lines)\n";
        for (heading, kind) in [
            ("Tests for calc.py", "test"),
            ("Tests", "test"),
            ("Documentation of calc", "document"),
            ("Add a calc history", "implement"),
            ("Login with Google", "implement"),
            ("Customer reviews page", "implement"),
            ("Login", "review"),
            ("User accounts", "review"),
            ("Review the login", "review"),
            ("Security audit", "review"),
        ] {
            let spec = format!("# P\n\n## {heading}\n\nAs described.\n{files}");
            let tasks = RuleBasedBrain.decompose_plan(&spec, &[], 1).unwrap();
            assert_eq!(tasks[0].title, heading);
            assert_eq!(tasks[0].task_type.as_deref(), Some(kind), "{heading}");
        }
    }

    #[test]
    fn test_assign_architecture_to_claude() {
        let brain = RuleBasedBrain;
        let task = Task::new("T-001", "Design the API architecture", "...");
        let tools = vec![AgentType::Claude, AgentType::Codex];
        let result = brain.assign_task(&task, &tools).unwrap();
        assert_eq!(result, AgentType::Claude);
    }

    #[test]
    fn test_assign_implementation_to_codex() {
        let brain = RuleBasedBrain;
        let task = Task::new("T-002", "Implement the login endpoint", "...");
        let tools = vec![AgentType::Claude, AgentType::Codex];
        let result = brain.assign_task(&task, &tools).unwrap();
        assert_eq!(result, AgentType::Codex);
    }

    #[test]
    fn test_route_knowledge_research() {
        let brain = RuleBasedBrain;
        let result = brain
            .route_knowledge("Research finding: Codex CLI supports MCP server mode")
            .unwrap();
        assert_eq!(result, KnowledgeCategory::Research);
    }

    #[test]
    fn test_route_knowledge_decision() {
        let brain = RuleBasedBrain;
        let result = brain
            .route_knowledge("We decided to use Rust for the orchestrator")
            .unwrap();
        assert_eq!(result, KnowledgeCategory::Decision);
    }

    #[test]
    fn test_assign_testing_to_gemini() {
        let brain = RuleBasedBrain;
        let task = Task::new("T-003", "Write unit tests for auth module", "...");
        let tools = vec![AgentType::Claude, AgentType::Codex, AgentType::Gemini];
        let result = brain.assign_task(&task, &tools).unwrap();
        assert_eq!(result, AgentType::Gemini);
    }

    #[test]
    fn test_assign_docs_to_gemini() {
        let brain = RuleBasedBrain;
        let task = Task::new("T-004", "API documentation update", "Update the API docs");
        let tools = vec![AgentType::Claude, AgentType::Codex, AgentType::Gemini];
        let result = brain.assign_task(&task, &tools).unwrap();
        assert_eq!(result, AgentType::Gemini);
    }

    /// The tool each heading of a spec gets, through the same two steps as `forge plan`.
    fn planned(title: &str, tools: &[AgentType]) -> AgentType {
        let brain = RuleBasedBrain;
        let spec = format!("# App\n\n## {title}\n");
        let task = &brain.decompose_plan(&spec, tools, 1).unwrap()[0];
        assert_eq!(task.title, title);
        brain.assign_task(task, tools).unwrap()
    }

    #[test]
    fn a_planned_task_goes_to_the_tool_its_title_asks_for() {
        use AgentType::{Claude, Codex, Gemini};
        let all = [Claude, Codex, Gemini];
        for (title, tool) in [
            ("Unit tests for login", Gemini),
            ("Add tests for the parser", Gemini),
            ("Testing", Gemini),
            ("Test coverage", Gemini),
            ("User documentation", Gemini),
            ("Create the API docs", Gemini),
            ("README", Gemini),
            ("Database schema design", Claude),
            ("Architecture", Claude),
            ("Security review", Claude),
            ("Test plan", Claude),
            ("User accounts", Codex),
            ("Implement search", Codex),
            ("Refactor the importer", Codex),
            // One word inside another says nothing.
            ("Contest page", Codex),
            ("Latest news", Codex),
            ("Doctor appointments", Codex),
            ("Planet list", Codex),
            ("Plane tickets", Codex),
            ("Old planes", Codex),
            ("Plans for the week", Claude),
            ("Planning", Claude),
            // Features, not checking work.
            ("Sales report", Codex),
            ("Validate input", Codex),
        ] {
            assert_eq!(planned(title, &all), tool, "{title}");
        }
    }

    #[test]
    fn a_tool_that_is_not_there_gets_nothing() {
        use AgentType::{Claude, Codex, Gemini};
        assert_eq!(planned("Unit tests", &[Claude, Codex]), Codex);
        assert_eq!(planned("Architecture", &[Codex, Gemini]), Codex);
        assert_eq!(planned("User accounts", &[Claude, Gemini]), Gemini);
        assert_eq!(planned("Unit tests", &[Claude]), Claude);
    }

    #[test]
    fn the_title_decides_before_the_description() {
        let task = Task::new("T-001", "Unit tests for login", "Read the design first");
        let tools = [AgentType::Claude, AgentType::Codex, AgentType::Gemini];
        assert_eq!(
            RuleBasedBrain.assign_task(&task, &tools).unwrap(),
            AgentType::Gemini
        );
    }

    #[test]
    fn a_word_inside_another_does_not_choose_the_tool() {
        let brain = RuleBasedBrain;
        // "add" is in "address"; the words that count are in neither place, so the id decides.
        let task = Task::new("T-003", "Address book", "Latest contestants");
        let tools = [AgentType::Claude, AgentType::Codex, AgentType::Gemini];
        assert_eq!(brain.assign_task(&task, &tools).unwrap(), AgentType::Claude);
    }

    #[test]
    fn test_fallback_round_robin() {
        let brain = RuleBasedBrain;
        // "Setup" doesn't match any keyword heuristic — falls through to round-robin
        let task1 = Task::new("T-003", "Setup environment", "Configure dev setup");
        let task2 = Task::new("T-004", "Setup environment", "Configure dev setup");
        let tools = vec![AgentType::Claude, AgentType::Codex, AgentType::Gemini];
        let r1 = brain.assign_task(&task1, &tools).unwrap(); // 3 % 3 = 0 → Claude
        let r2 = brain.assign_task(&task2, &tools).unwrap(); // 4 % 3 = 1 → Codex
        assert_eq!(r1, AgentType::Claude);
        assert_eq!(r2, AgentType::Codex);
    }

    #[test]
    fn test_decompose_plan_from_headers() {
        let brain = RuleBasedBrain;
        let spec = "# My Project\n## Authentication\n## Database\n## API endpoints\n";
        let tasks = brain.decompose_plan(spec, &[AgentType::Claude], 1).unwrap();
        assert_eq!(tasks.len(), 3);
        assert_eq!(tasks[0].title, "Authentication");
        assert_eq!(tasks[1].title, "Database");
    }

    #[test]
    fn test_decompose_plan_with_start_id_offset() {
        let brain = RuleBasedBrain;
        let spec = "## Caching\n## Monitoring\n";
        let tasks = brain.decompose_plan(spec, &[AgentType::Claude], 5).unwrap();
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].id, "T-005");
        assert_eq!(tasks[1].id, "T-006");
    }

    #[test]
    fn test_decompose_plan_fallback_uses_start_id() {
        let brain = RuleBasedBrain;
        // No ## headers → single fallback task
        let spec = "Just a plain spec with no headers.";
        let tasks = brain
            .decompose_plan(spec, &[AgentType::Claude], 10)
            .unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].id, "T-010");
    }

    #[test]
    fn test_is_user_facing_positive() {
        assert!(is_user_facing(
            "Add dashboard sidebar",
            "Create navigation component"
        ));
        assert!(is_user_facing("Fix button styles", "Update CSS"));
        assert!(is_user_facing(
            "Terminal improvements",
            "Improve terminal output"
        ));
        assert!(is_user_facing("Create login form", "Authentication form"));
        assert!(is_user_facing(
            "Layout restructure",
            "Update the page layout"
        ));
    }

    #[test]
    fn test_is_user_facing_negative() {
        // Only clearly internal/infra tasks are non-user-facing
        assert!(!is_user_facing(
            "Refactor auth module",
            "Clean up internal code"
        ));
        assert!(!is_user_facing("Update CI pipeline", "Fix GitHub Actions"));
        assert!(!is_user_facing(
            "Dockerfile optimization",
            "Reduce image size"
        ));
        assert!(!is_user_facing(
            "Dependency upgrade",
            "Bump all packages to latest"
        ));
        assert!(!is_user_facing(
            "Database migration",
            "Add new schema columns"
        ));
    }

    #[test]
    fn test_is_user_facing_games_and_features() {
        // The old heuristic missed entire categories. Games, CLIs, APIs
        // are all user-facing and must get UAT tasks.
        assert!(is_user_facing(
            "Design High Score Feature",
            "Add high score tracking"
        ));
        assert!(is_user_facing(
            "Implement Combo Multiplier",
            "Combo system for scoring"
        ));
        assert!(is_user_facing(
            "Add caching layer",
            "Redis integration for faster responses"
        ));
        assert!(is_user_facing(
            "Optimize database queries",
            "Improve SQL performance"
        ));
    }

    #[test]
    fn test_uat_criteria_skips_technical() {
        let criteria = generate_uat_criteria(
            "Add navigation menu",
            &[
                "Menu items are visible".to_string(),
                "All tests pass".to_string(), // technical → skip
                "Code compiles without errors".to_string(), // technical → skip
                "Links work correctly".to_string(),
            ],
        );

        // Should have: "Can reach target in 3 clicks" + "Verify: Menu items are visible" + "Verify: Links work correctly"
        assert!(criteria.iter().any(|c| c.contains("3 clicks")));
        assert!(criteria.iter().any(|c| c.starts_with("Verify: Menu items")));
        assert!(criteria.iter().any(|c| c.starts_with("Verify: Links work")));
        // Should NOT have technical criteria
        assert!(!criteria.iter().any(|c| c.contains("tests pass")));
        assert!(!criteria.iter().any(|c| c.contains("compiles")));
    }
}
