#![allow(deprecated)]

use assert_cmd::Command;
use forge_orchestrator::core::task::{Task, TaskPhase, TaskStatus};
use predicates::prelude::*;
use tempfile::TempDir;

mod common;

fn forge_cmd() -> Command {
    common::forge()
}

fn setup_project_with_tasks(dir: &TempDir) {
    // Git init
    common::git()
        .args(["init"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    // Forge init
    forge_cmd()
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "init",
            "--name",
            "MCPTest",
        ])
        .assert()
        .success();

    // Create SPEC and generate plan
    std::fs::write(
        dir.path().join("SPEC.md"),
        "# Spec\n\n## Auth\nBuild auth\n\n## API\nBuild API\n",
    )
    .unwrap();

    forge_cmd()
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "plan",
            "--generate",
        ])
        .assert()
        .success();
}

fn mcp_call(dir: &TempDir, input: &str) -> String {
    let output = forge_cmd()
        .args(["--project", dir.path().to_str().unwrap(), "mcp"])
        .write_stdin(input)
        .output()
        .expect("failed to run forge mcp");

    String::from_utf8(output.stdout).unwrap_or_default()
}

fn last_response(output: &str) -> String {
    output.lines().last().unwrap_or("").to_string()
}

#[test]
fn test_mcp_initialize() {
    let dir = TempDir::new().unwrap();
    setup_project_with_tasks(&dir);

    let input = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;
    let output = mcp_call(&dir, input);
    let resp = last_response(&output);

    assert!(resp.contains("forge-mcp"), "Should contain server name");
    assert!(
        resp.contains("2024-11-05"),
        "Should contain protocol version"
    );
}

#[test]
fn test_mcp_tools_list() {
    let dir = TempDir::new().unwrap();
    setup_project_with_tasks(&dir);

    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        "\n",
    );
    let output = mcp_call(&dir, input);
    let resp = last_response(&output);

    assert!(resp.contains("forge_get_tasks"));
    assert!(resp.contains("forge_claim_task"));
    assert!(resp.contains("forge_complete_task"));
    assert!(resp.contains("forge_get_state"));
    assert!(resp.contains("forge_get_plan"));
    assert!(resp.contains("forge_capture_knowledge"));
    assert!(resp.contains("forge_get_knowledge"));
    assert!(resp.contains("forge_check_drift"));
    assert!(resp.contains("forge_get_health"));
}

#[test]
fn test_mcp_get_tasks() {
    let dir = TempDir::new().unwrap();
    setup_project_with_tasks(&dir);

    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"forge_get_tasks","arguments":{}}}"#,
        "\n",
    );
    let output = mcp_call(&dir, input);
    let resp = last_response(&output);

    assert!(resp.contains("T-001"));
    assert!(resp.contains("T-002"));
    assert!(resp.contains("Auth"));
    assert!(resp.contains("API"));
}

#[test]
fn test_mcp_get_state() {
    let dir = TempDir::new().unwrap();
    setup_project_with_tasks(&dir);

    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"forge_get_state","arguments":{}}}"#,
        "\n",
    );
    let output = mcp_call(&dir, input);
    let resp = last_response(&output);

    assert!(resp.contains("MCPTest"));
    assert!(resp.contains("task_summary"));
}

#[test]
fn test_mcp_get_plan() {
    let dir = TempDir::new().unwrap();
    setup_project_with_tasks(&dir);

    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"forge_get_plan","arguments":{}}}"#,
        "\n",
    );
    let output = mcp_call(&dir, input);
    let resp = last_response(&output);

    assert!(resp.contains("Master Plan"));
    assert!(resp.contains("Auth"));
}

#[test]
fn test_mcp_claim_and_complete_flow() {
    let dir = TempDir::new().unwrap();
    setup_project_with_tasks(&dir);

    // Claim T-001
    let claim_input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"forge_claim_task","arguments":{"task_id":"T-001","agent":"claude"}}}"#,
        "\n",
    );
    let claim_output = mcp_call(&dir, claim_input);
    let claim_resp = last_response(&claim_output);
    assert!(claim_resp.contains("claimed by claude"));

    // Complete T-001
    let complete_input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"forge_complete_task","arguments":{"task_id":"T-001","result_summary":"Auth done"}}}"#,
        "\n",
    );
    let complete_output = mcp_call(&dir, complete_input);
    let complete_resp = last_response(&complete_output);
    assert!(complete_resp.contains("completed"));
    assert!(complete_resp.contains("T-002")); // Newly available

    // Verify status reflects completion
    forge_cmd()
        .args(["--project", dir.path().to_str().unwrap(), "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("1 done"));
}

#[test]
fn test_mcp_claim_already_claimed_task() {
    let dir = TempDir::new().unwrap();
    setup_project_with_tasks(&dir);

    // Claim T-001 first
    let input1 = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"forge_claim_task","arguments":{"task_id":"T-001","agent":"claude"}}}"#,
        "\n",
    );
    mcp_call(&dir, input1);

    // Try to claim again — should error
    let input2 = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"forge_claim_task","arguments":{"task_id":"T-001","agent":"codex"}}}"#,
        "\n",
    );
    let output = mcp_call(&dir, input2);
    let resp = last_response(&output);
    assert!(resp.contains("not pending") || resp.contains("isError"));
}

#[test]
fn test_mcp_ping() {
    let dir = TempDir::new().unwrap();
    setup_project_with_tasks(&dir);

    let input = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let output = mcp_call(&dir, input);
    let resp = last_response(&output);
    assert!(resp.contains("\"result\":{}") || resp.contains("\"result\": {}"));
}

#[test]
fn test_mcp_capture_and_query_knowledge() {
    let dir = TempDir::new().unwrap();
    setup_project_with_tasks(&dir);

    // Capture a knowledge entry
    let capture_input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"forge_capture_knowledge","arguments":{"title":"JWT tokens expire","content":"Research finding: JWT tokens should have 15-minute expiry with refresh tokens for security.","tags":["auth","jwt","security"]}}}"#,
        "\n",
    );
    let capture_output = mcp_call(&dir, capture_input);
    let capture_resp = last_response(&capture_output);
    assert!(capture_resp.contains("Knowledge captured"));
    assert!(capture_resp.contains("research")); // auto-classified as research

    // Query knowledge
    let query_input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"forge_get_knowledge","arguments":{"query":"jwt"}}}"#,
        "\n",
    );
    let query_output = mcp_call(&dir, query_input);
    let query_resp = last_response(&query_output);
    assert!(query_resp.contains("JWT tokens expire"));
    assert!(query_resp.contains("count"));
}

#[test]
fn test_mcp_capture_with_explicit_category() {
    let dir = TempDir::new().unwrap();
    setup_project_with_tasks(&dir);

    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"forge_capture_knowledge","arguments":{"title":"Use Rust for orchestrator","content":"We decided to use Rust for the orchestrator binary.","category":"decisions","source":"team discussion","task_id":"T-001"}}}"#,
        "\n",
    );
    let output = mcp_call(&dir, input);
    let resp = last_response(&output);
    assert!(resp.contains("decisions"));

    // List by category
    let list_input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"forge_get_knowledge","arguments":{"category":"decisions"}}}"#,
        "\n",
    );
    let list_output = mcp_call(&dir, list_input);
    let list_resp = last_response(&list_output);
    assert!(list_resp.contains("Use Rust for orchestrator"));
}

#[test]
fn test_mcp_get_health() {
    let dir = TempDir::new().unwrap();
    setup_project_with_tasks(&dir);

    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"forge_get_health","arguments":{}}}"#,
        "\n",
    );
    let output = mcp_call(&dir, input);
    let resp = last_response(&output);

    assert!(resp.contains("health_score"));
    assert!(resp.contains("findings"));
    assert!(resp.contains("summary"));
}

#[test]
fn test_mcp_check_drift() {
    let dir = TempDir::new().unwrap();
    setup_project_with_tasks(&dir);

    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"forge_check_drift","arguments":{}}}"#,
        "\n",
    );
    let output = mcp_call(&dir, input);
    let resp = last_response(&output);

    assert!(resp.contains("drift"));
    assert!(resp.contains("summary"));
    // SPEC.md exists in test project, so drift should have vision_alignment
    assert!(resp.contains("vision_alignment"));
}

/// The free brain, through the program: work of the spec is no drift, other work is, and it is
/// named. Before anything is done there is no score.
#[test]
fn drift_is_measured_without_a_model_and_names_the_task() {
    let dir = TempDir::new().unwrap();
    setup_project_with_tasks(&dir);
    let project = dir.path().to_str().unwrap();
    std::fs::write(
        dir.path().join("SPEC.md"),
        "# Todo list\nA command line tool for a todo list.\n\n## Auth\nUsers log in with a password.\n\n\
         ## API\nEntries have a title and a due date.\n\n## Export\nWrite the list as CSV.\n",
    )
    .unwrap();
    let call = |name: &str, arguments: serde_json::Value| -> serde_json::Value {
        let output = mcp_call(&dir, &tool_call(name, arguments));
        let response: serde_json::Value = serde_json::from_str(&last_response(&output)).unwrap();
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        serde_json::from_str(text).unwrap_or_else(|_| text.into())
    };
    let finish = |id: &str| {
        call(
            "forge_claim_task",
            serde_json::json!({"task_id": id, "agent": "claude"}),
        );
        call(
            "forge_complete_task",
            serde_json::json!({"task_id": id, "agent": "claude"}),
        );
    };
    let drift = || call("forge_check_drift", serde_json::json!({}))["drift"].clone();
    let doctor = || {
        let output = forge_cmd()
            .args(["--project", project, "doctor", "--json"])
            .output()
            .unwrap();
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let checks = report["checks"].as_array().unwrap().clone();
        checks.into_iter().find(|c| c["name"] == "drift").unwrap()
    };

    let before = drift();
    let score = before.get("vision_alignment");
    assert_eq!(score, Some(&serde_json::Value::Null), "{before}");
    assert_eq!(doctor()["status"], "SKIP");

    finish("T-001");
    let on_spec = drift();
    assert_eq!(on_spec["vision_alignment"], 0.0, "{on_spec}");
    assert_eq!(on_spec["off_spec_tasks"], serde_json::json!([]));
    assert_eq!(doctor()["status"], "OK");

    // Its check and its acceptance test are completed tasks too, and are not judged a second time.
    for (id, phase) in [("V-001", TaskPhase::Verify), ("U-001", TaskPhase::Uat)] {
        let mut task = Task::new(id, "Check it", "Check it");
        task.parent_task = Some("T-001".into());
        task.phase = Some(phase);
        task.status = TaskStatus::Completed;
        task.write_json(&dir.path().join(".forge")).unwrap();
    }
    let health = call("forge_get_health", serde_json::json!({}));
    for report in [drift(), health["drift"].clone()] {
        assert_eq!(report["judged_tasks"], 1, "{report}");
        assert_eq!(report["completed_tasks"], 3, "{report}");
    }
    let line = doctor()["detail"].to_string();
    assert!(line.contains("judged=1 completed=3 of "), "{line}");

    let created = call(
        "forge_create_task",
        serde_json::json!({"title": "Bitcoin wallet", "description": "Pay with coins"}),
    );
    let id = created["task_id"].as_str().unwrap().to_string();
    finish(&id);
    let off_spec = drift();
    assert_eq!(off_spec["vision_alignment"], 0.5, "{off_spec}");
    assert_eq!(off_spec["off_spec_tasks"][0]["id"], id.as_str());
    let health = call("forge_get_health", serde_json::json!({}));
    assert_eq!(health["drift"]["vision_alignment"], 0.5);
    assert_eq!(health["drift"]["off_spec_tasks"][0]["id"], id.as_str());
    let line = doctor();
    assert_eq!(line["status"], "WARN", "{line}");
    assert!(line["detail"].as_str().unwrap().contains("Bitcoin wallet"));

    // With a model that cannot be reached there is no score, and the server still answers.
    forge_cmd()
        .args(["--project", project, "config", "brain", "openai"])
        .assert()
        .success();
    let output = forge_cmd()
        .args(["--project", project, "mcp"])
        .env("OPENAI_API_KEY", "not-a-key")
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .write_stdin(tool_call("forge_check_drift", serde_json::json!({})))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stdout).into_owned();
    let said = last_response(&said);
    assert!(said.contains("Not measured"), "{said}");
    assert!(!said.contains("not-a-key"), "{said}");
}

fn tool_call(name: &str, arguments: serde_json::Value) -> String {
    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;
    let call = serde_json::json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": { "name": name, "arguments": arguments }
    });
    format!("{init}\n{call}\n")
}

fn tool_text(output: &str) -> String {
    let resp: serde_json::Value = serde_json::from_str(&last_response(output)).unwrap();
    assert_ne!(resp["result"]["isError"], true, "tool error: {resp}");
    resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string()
}

/// The outcome of a completed task is readable
/// through `forge_get_tasks`, byte-equal, with the agent that completed it.
#[test]
fn test_mcp_get_tasks_returns_outcome_and_completing_agent() {
    let dir = TempDir::new().unwrap();
    setup_project_with_tasks(&dir);
    let summary = "Added four doctest examples to naturalsize — 10/10 pass; \"quoted\", back\\slash, ünïcode ✓";

    let claim = mcp_call(
        &dir,
        &tool_call(
            "forge_claim_task",
            serde_json::json!({"task_id": "T-001", "agent": "claude"}),
        ),
    );
    assert!(tool_text(&claim).contains("claimed by claude"));

    let complete = mcp_call(
        &dir,
        &tool_call(
            "forge_complete_task",
            serde_json::json!({"task_id": "T-001", "result_summary": summary}),
        ),
    );
    assert!(tool_text(&complete).contains("T-001 completed"));

    let list = mcp_call(&dir, &tool_call("forge_get_tasks", serde_json::json!({})));
    let tasks: serde_json::Value = serde_json::from_str(&tool_text(&list)).unwrap();
    let t1 = tasks["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "T-001")
        .unwrap();
    assert_eq!(t1["status"], "completed");
    assert_eq!(
        t1["result_summary"].as_str().unwrap().as_bytes(),
        summary.as_bytes()
    );
    assert_eq!(t1["completed_by"], "claude");
    assert_eq!(t1["completed_by_source"], "claimer");
    assert!(t1["completed_at"].is_string());

    // Not yet completed: outcome fields present and null.
    let t2 = tasks["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "T-002")
        .unwrap();
    assert!(t2["result_summary"].is_null() && t2["completed_by"].is_null());

    // The task's markdown view shows the outcome too.
    let md = std::fs::read_to_string(dir.path().join(".forge/tasks/T-001.md")).unwrap();
    assert!(
        md.contains("## Outcome")
            && md.contains("**Completed by:** claude (claimer)")
            && md.contains(summary)
    );

    // The completion event now names the agent.
    let events = std::fs::read_to_string(dir.path().join(".forge/events.jsonl")).unwrap();
    let ev: serde_json::Value = events
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|e| e["event_type"] == "task_completed" && e["task_id"] == "T-001")
        .expect("task_completed event");
    assert_eq!(ev["agent"], "claude");
}

/// An explicit `agent` on completion overrides the claimer.
#[test]
fn test_mcp_complete_task_explicit_agent() {
    let dir = TempDir::new().unwrap();
    setup_project_with_tasks(&dir);
    mcp_call(
        &dir,
        &tool_call(
            "forge_claim_task",
            serde_json::json!({"task_id": "T-001", "agent": "claude"}),
        ),
    );
    mcp_call(
        &dir,
        &tool_call(
            "forge_complete_task",
            serde_json::json!({"task_id": "T-001", "agent": "codex", "result_summary": "done by codex"}),
        ),
    );
    let list = mcp_call(
        &dir,
        &tool_call(
            "forge_get_tasks",
            serde_json::json!({"status": "completed"}),
        ),
    );
    let tasks: serde_json::Value = serde_json::from_str(&tool_text(&list)).unwrap();
    assert_eq!(tasks["count"], 1);
    assert_eq!(tasks["tasks"][0]["completed_by"], "codex");
    assert_eq!(tasks["tasks"][0]["completed_by_source"], "explicit");
    assert_eq!(tasks["tasks"][0]["result_summary"], "done by codex");

    // An invalid agent is refused, not silently ignored.
    let bad = mcp_call(
        &dir,
        &tool_call(
            "forge_complete_task",
            serde_json::json!({"task_id": "T-002", "agent": "nobody"}),
        ),
    );
    assert!(last_response(&bad).contains("Invalid agent"));
    let any = mcp_call(
        &dir,
        &tool_call(
            "forge_complete_task",
            serde_json::json!({"task_id": "T-002", "agent": "any"}),
        ),
    );
    assert!(last_response(&any).contains("Invalid agent"));

    // An unclaimed task (assigned_to "any") completed without an agent: completed_by stays null.
    let t2_path = dir.path().join(".forge/tasks/T-002.json");
    let mut t2_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&t2_path).unwrap()).unwrap();
    t2_json["assigned_to"] = serde_json::json!("any");
    std::fs::write(&t2_path, serde_json::to_string_pretty(&t2_json).unwrap()).unwrap();
    mcp_call(
        &dir,
        &tool_call(
            "forge_complete_task",
            serde_json::json!({"task_id": "T-002", "result_summary": "x"}),
        ),
    );
    let list = mcp_call(
        &dir,
        &tool_call(
            "forge_get_tasks",
            serde_json::json!({"status": "completed"}),
        ),
    );
    let tasks: serde_json::Value = serde_json::from_str(&tool_text(&list)).unwrap();
    let t2 = tasks["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "T-002")
        .unwrap();
    assert!(
        t2["completed_by"].is_null() && t2["completed_by_source"].is_null(),
        "unclaimed task must not record 'any': {t2}"
    );
    assert_eq!(t2["result_summary"], "x");
}

/// A second completion that gives no summary keeps the stored
/// outcome (summary, completing agent and its source, completion time) instead of nulling it.
#[test]
fn test_mcp_recompletion_without_summary_keeps_outcome() {
    let dir = TempDir::new().unwrap();
    setup_project_with_tasks(&dir);
    let summary = "First outcome — \"kept\", back\\slash, ünïcode ✓";
    mcp_call(
        &dir,
        &tool_call(
            "forge_claim_task",
            serde_json::json!({"task_id": "T-001", "agent": "claude"}),
        ),
    );
    let first = mcp_call(
        &dir,
        &tool_call(
            "forge_complete_task",
            serde_json::json!({"task_id": "T-001", "agent": "codex", "result_summary": summary}),
        ),
    );
    assert!(tool_text(&first).contains("T-001 completed"));
    let read_t1 = || -> serde_json::Value {
        let list = mcp_call(&dir, &tool_call("forge_get_tasks", serde_json::json!({})));
        let tasks: serde_json::Value = serde_json::from_str(&tool_text(&list)).unwrap();
        tasks["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == "T-001")
            .unwrap()
            .clone()
    };
    let before = read_t1();

    // Second completion: no summary, no agent.
    let second = mcp_call(
        &dir,
        &tool_call(
            "forge_complete_task",
            serde_json::json!({"task_id": "T-001"}),
        ),
    );
    assert!(tool_text(&second).contains("T-001 completed"));

    let t1 = read_t1();
    assert_eq!(t1["status"], "completed");
    assert_eq!(
        t1["result_summary"].as_str().unwrap().as_bytes(),
        summary.as_bytes()
    );
    assert_eq!(t1["completed_by"], "codex");
    assert_eq!(t1["completed_by_source"], "explicit");
    assert_eq!(t1["completed_at"], before["completed_at"]);

    // The task file and its markdown view keep it too, not only the event log.
    let json = std::fs::read_to_string(dir.path().join(".forge/tasks/T-001.json")).unwrap();
    let stored: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(stored["result_summary"], summary);
    let md = std::fs::read_to_string(dir.path().join(".forge/tasks/T-001.md")).unwrap();
    assert!(md.contains(summary));

    // Both completion events carry the kept summary, so the log agrees with the record.
    let events = std::fs::read_to_string(dir.path().join(".forge/events.jsonl")).unwrap();
    let completed: Vec<serde_json::Value> = events
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|e| e["event_type"] == "task_completed" && e["task_id"] == "T-001")
        .collect();
    assert_eq!(completed.len(), 2);
    for e in &completed {
        assert!(e["message"].as_str().unwrap().contains(summary), "{e}");
        assert_eq!(e["agent"], "codex");
    }

    // A later completion that does give a summary replaces it.
    mcp_call(
        &dir,
        &tool_call(
            "forge_complete_task",
            serde_json::json!({"task_id": "T-001", "result_summary": "Second outcome"}),
        ),
    );
    assert_eq!(read_t1()["result_summary"], "Second outcome");
}

/// A non-string `agent` is refused, not read as "no agent".
#[test]
fn test_mcp_complete_task_refuses_non_string_agent() {
    let dir = TempDir::new().unwrap();
    setup_project_with_tasks(&dir);
    for bad in [
        serde_json::json!(42),
        serde_json::json!(["claude"]),
        serde_json::json!(true),
    ] {
        let out = mcp_call(
            &dir,
            &tool_call(
                "forge_complete_task",
                serde_json::json!({"task_id": "T-001", "agent": bad}),
            ),
        );
        assert!(
            last_response(&out).contains("Invalid agent"),
            "{bad}: {out}"
        );
    }
    // Same for a non-string result_summary: refused, not read as "no summary".
    let out = mcp_call(
        &dir,
        &tool_call(
            "forge_complete_task",
            serde_json::json!({"task_id": "T-001", "result_summary": 123}),
        ),
    );
    assert!(
        last_response(&out).contains("Invalid result_summary"),
        "{out}"
    );
    let list = mcp_call(
        &dir,
        &tool_call(
            "forge_get_tasks",
            serde_json::json!({"status": "completed"}),
        ),
    );
    let tasks: serde_json::Value = serde_json::from_str(&tool_text(&list)).unwrap();
    assert_eq!(
        tasks["count"], 0,
        "a refused completion must not complete the task"
    );

    // JSON null means "not given": the claimer fallback applies, marked as such.
    mcp_call(
        &dir,
        &tool_call(
            "forge_claim_task",
            serde_json::json!({"task_id": "T-001", "agent": "claude"}),
        ),
    );
    let out = mcp_call(
        &dir,
        &tool_call(
            "forge_complete_task",
            serde_json::json!({"task_id": "T-001", "agent": null, "result_summary": "ok"}),
        ),
    );
    assert!(tool_text(&out).contains("T-001 completed"));
    let list = mcp_call(
        &dir,
        &tool_call(
            "forge_get_tasks",
            serde_json::json!({"status": "completed"}),
        ),
    );
    let tasks: serde_json::Value = serde_json::from_str(&tool_text(&list)).unwrap();
    assert_eq!(tasks["tasks"][0]["completed_by"], "claude");
    assert_eq!(tasks["tasks"][0]["completed_by_source"], "claimer");
}

/// MCP-only project: a bare `.forge/` made with the filesystem, so no CLI call is involved.
fn bare_forge_project() -> TempDir {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join(".forge")).unwrap();
    dir
}

fn tool_json(output: &str) -> serde_json::Value {
    serde_json::from_str(&tool_text(output)).unwrap()
}

/// A task is created, claimed and completed
/// through MCP alone, and shows in `forge_get_tasks` with its outcome.
#[test]
fn test_mcp_create_claim_complete_get_tasks() {
    let dir = bare_forge_project();
    let title = "Add a --json flag to status";
    let description = "Print the task board as JSON — \"quoted\", ünïcode ✓";

    let created = tool_json(&mcp_call(
        &dir,
        &tool_call(
            "forge_create_task",
            serde_json::json!({"title": title, "description": description}),
        ),
    ));
    let id = created["task_id"].as_str().expect("task_id").to_string();
    assert_eq!(id, "T-001");
    assert_eq!(created["status"], "pending");

    let claim = mcp_call(
        &dir,
        &tool_call(
            "forge_claim_task",
            serde_json::json!({"task_id": id, "agent": "claude"}),
        ),
    );
    assert!(tool_text(&claim).contains("claimed by claude"));

    let complete = mcp_call(
        &dir,
        &tool_call(
            "forge_complete_task",
            serde_json::json!({"task_id": id, "agent": "claude", "result_summary": "Added --json"}),
        ),
    );
    assert!(tool_text(&complete).contains(&format!("{id} completed")));

    let tasks = tool_json(&mcp_call(
        &dir,
        &tool_call("forge_get_tasks", serde_json::json!({})),
    ));
    assert_eq!(tasks["count"], 1, "exactly one task: {tasks}");
    let t = &tasks["tasks"][0];
    assert_eq!(t["id"], id.as_str());
    assert_eq!(t["title"], title);
    assert_eq!(t["status"], "completed");
    assert_eq!(t["completed_by"], "claude");
    assert_eq!(t["completed_by_source"], "explicit");
    assert_eq!(t["result_summary"], "Added --json");

    // The description is stored byte-equal on the task file.
    let stored: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join(format!(".forge/tasks/{id}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(stored["description"], description);

    // The creation is in the audit trail.
    let events = std::fs::read_to_string(dir.path().join(".forge/events.jsonl")).unwrap();
    assert!(
        events
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .any(|e| e["event_type"] == "task_created" && e["task_id"] == id.as_str())
    );
}

/// New ids continue after the plan's tasks and never overwrite one; bad input creates nothing.
#[test]
fn test_mcp_create_task_numbering_and_validation() {
    let dir = TempDir::new().unwrap();
    setup_project_with_tasks(&dir);
    let before = tool_json(&mcp_call(
        &dir,
        &tool_call("forge_get_tasks", serde_json::json!({})),
    ));
    let n = before["count"].as_u64().unwrap();
    assert!(n >= 2);

    let created = tool_json(&mcp_call(
        &dir,
        &tool_call(
            "forge_create_task",
            serde_json::json!({"title": "Extra", "description": "d"}),
        ),
    ));
    assert_eq!(created["task_id"], format!("T-{:03}", n + 1));
    let after = tool_json(&mcp_call(
        &dir,
        &tool_call("forge_get_tasks", serde_json::json!({})),
    ));
    assert_eq!(after["count"].as_u64().unwrap(), n + 1);

    for bad in [
        serde_json::json!({"description": "no title"}),
        serde_json::json!({"title": "  ", "description": "blank title"}),
        serde_json::json!({"title": 42, "description": "d"}),
        serde_json::json!({"title": "t"}),
        serde_json::json!({"title": "t", "description": ["d"]}),
        serde_json::json!({"title": "two\nlines", "description": "d"}),
    ] {
        let out = mcp_call(&dir, &tool_call("forge_create_task", bad.clone()));
        let resp: serde_json::Value = serde_json::from_str(&last_response(&out)).unwrap();
        assert_eq!(
            resp["result"]["isError"], true,
            "{bad} should be refused: {resp}"
        );
    }
    let still = tool_json(&mcp_call(
        &dir,
        &tool_call("forge_get_tasks", serde_json::json!({})),
    ));
    assert_eq!(
        still["count"].as_u64().unwrap(),
        n + 1,
        "refused calls created nothing"
    );
}

/// Concurrent MCP servers creating tasks get distinct ids: one call, one task, none lost.
#[test]
fn test_mcp_create_task_concurrent_calls_get_distinct_ids() {
    let dir = bare_forge_project();
    let path = dir.path().to_path_buf();
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let path = path.clone();
            std::thread::spawn(move || {
                let input = tool_call(
                    "forge_create_task",
                    serde_json::json!({"title": format!("Task {i}"), "description": "d"}),
                );
                let out = forge_cmd()
                    .args(["--project", path.to_str().unwrap(), "mcp"])
                    .write_stdin(input)
                    .output()
                    .unwrap();
                let out = String::from_utf8(out.stdout).unwrap();
                tool_json(&out)["task_id"].as_str().unwrap().to_string()
            })
        })
        .collect();
    let mut ids: Vec<String> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    ids.sort();
    let mut unique = ids.clone();
    unique.dedup();
    assert_eq!(unique.len(), 8, "duplicate ids: {ids:?}");
    let files = std::fs::read_dir(path.join(".forge/tasks"))
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".json")
        })
        .count();
    assert_eq!(files, 8, "each call wrote exactly one task file");
}
