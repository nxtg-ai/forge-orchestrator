#![allow(deprecated)] // cargo_bin deprecation — tracked, not blocking

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::TempDir;

mod common;

fn forge_cmd() -> Command {
    common::forge()
}

#[test]
fn test_init_creates_forge_directory() {
    let dir = TempDir::new().unwrap();

    // Initialize git (required for context discovery)
    common::git()
        .args(["init"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    forge_cmd()
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "init",
            "--name",
            "Test",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Forge initialized for Test"));

    assert!(dir.path().join(".forge").exists());
    assert!(dir.path().join(".forge/state.json").exists());
    assert!(dir.path().join(".forge/events.jsonl").exists());
    assert!(dir.path().join(".forge/governance.json").exists());
    assert!(dir.path().join(".forge/tasks").is_dir());
    assert!(dir.path().join(".forge/knowledge").is_dir());
}

#[test]
fn test_status_without_init_shows_warning() {
    let dir = TempDir::new().unwrap();

    forge_cmd()
        .args(["--project", dir.path().to_str().unwrap(), "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Forge is not initialized"));
}

#[test]
fn test_status_after_init_shows_dashboard() {
    let dir = TempDir::new().unwrap();

    common::git()
        .args(["init"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    // Init first
    forge_cmd()
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "init",
            "--name",
            "StatusTest",
        ])
        .assert()
        .success();

    // Status should show dashboard
    forge_cmd()
        .args(["--project", dir.path().to_str().unwrap(), "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("FORGE ORCHESTRATOR STATUS"))
        .stdout(predicate::str::contains("StatusTest"))
        .stdout(predicate::str::contains("0 total"));
}

#[test]
fn test_plan_generate_creates_tasks() {
    let dir = TempDir::new().unwrap();

    common::git()
        .args(["init"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    // Init
    forge_cmd()
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "init",
            "--name",
            "PlanTest",
        ])
        .assert()
        .success();

    // Create SPEC.md
    std::fs::write(
        dir.path().join("SPEC.md"),
        "# Spec\n\n## Auth\nBuild auth system\n\n## API\nBuild API layer\n",
    )
    .unwrap();

    // Generate plan
    forge_cmd()
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "plan",
            "--generate",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("CEO Mode"))
        .stdout(predicate::str::contains("Generated 2 tasks"))
        .stdout(predicate::str::contains("T-001"))
        .stdout(predicate::str::contains("T-002"));

    // Verify task files exist
    assert!(dir.path().join(".forge/tasks/T-001.json").exists());
    assert!(dir.path().join(".forge/tasks/T-002.json").exists());
    assert!(dir.path().join(".forge/plan.md").exists());
}

/// A project with a plan from its SPEC.md, and what a further `forge plan --generate` says.
struct Planned(TempDir);

impl Planned {
    fn new(spec: &str) -> Self {
        let world = Self(TempDir::new().unwrap());
        common::git()
            .args(["init"])
            .current_dir(world.0.path())
            .output()
            .unwrap();
        assert!(world.forge(&["init", "--name", "Again"]).0);
        assert!(world.plan(spec).0);
        world
    }

    fn command(&self) -> Command {
        let mut forge = forge_cmd();
        forge.args(["--project", self.0.path().to_str().unwrap()]);
        forge
    }

    fn forge(&self, args: &[&str]) -> (bool, String) {
        let output = self.command().args(args).output().unwrap();
        let text = [output.stdout, output.stderr].concat();
        (
            output.status.success(),
            String::from_utf8_lossy(&text).into(),
        )
    }

    fn plan(&self, spec: &str) -> (bool, String) {
        std::fs::write(self.0.path().join("SPEC.md"), spec).unwrap();
        self.forge(&["plan", "--generate"])
    }

    fn change(&self, id: &str, change: impl FnOnce(&mut serde_json::Value)) {
        let path = self.0.path().join(format!(".forge/tasks/{id}.json"));
        let mut task = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        change(&mut task);
        std::fs::write(&path, task.to_string()).unwrap();
    }

    /// Every file of the task folder and the plan, with its bytes.
    fn files(&self) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
        let forge = self.0.path().join(".forge");
        std::fs::read_dir(forge.join("tasks"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .chain([forge.join("plan.md")])
            .map(|path| (path.clone(), std::fs::read(path).unwrap()))
            .collect()
    }

    fn task(&self, id: &str) -> serde_json::Value {
        let path = self.0.path().join(format!(".forge/tasks/{id}.json"));
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }
}

/// Up to v1.11.0 "Tests for calc.py" beside `calc.py` was planned as a review, which writes nothing.
#[test]
fn a_review_of_an_older_forge_becomes_the_task_that_the_heading_asks_for() {
    let spec = "# App\n\n## Tests for calc.py\nAll four.\n\n## Login\nAs it is.\n";
    let world = Planned::new(spec);
    for file in ["calc.py", "login.py"] {
        std::fs::write(world.0.path().join(file), "x = 1\n").unwrap();
    }
    for id in ["T-001", "T-002"] {
        world.change(id, |task| {
            let title = task["title"].as_str().unwrap().to_string();
            task["description"] = format!("Review existing implementation of: {title}").into();
            task["task_type"] = "review".into();
        });
    }
    let (works, said) = world.plan(spec);
    assert!(works && said.contains("`forge task text T-001`"), "{said}");
    let (works, said) = world.forge(&["task", "text", "T-001", "T-002"]);
    assert!(works, "{said}");
    assert_eq!(world.task("T-001")["task_type"], "test", "{said}");
    assert_eq!(
        world.task("T-002")["task_type"],
        "review",
        "login.py is there"
    );
    let (_, said) = world.plan(spec);
    assert!(!said.contains("older forge"), "{said}");
}

#[test]
fn a_second_plan_from_the_same_spec_adds_nothing() {
    let spec = "# App\n\n## Login\nFiles: src/a.rs\n\n## Search\nA list.\n";
    let world = Planned::new(spec);
    world.change("T-001", |task| task["status"] = "completed".into());
    // Written code makes the default brain say "Review existing" for the same heading.
    std::fs::create_dir(world.0.path().join("src")).unwrap();
    std::fs::write(world.0.path().join("src/search.rs"), "pub fn search() {}\n").unwrap();
    let before = world.files();
    let (works, said) = world.plan(spec);
    assert!(works && said.contains("Nothing new to add"), "{said}");
    assert!(world.files() == before, "{said}");
}

#[test]
fn a_second_plan_adds_and_changes_only_what_the_spec_changed() {
    let world = Planned::new("# App\n\n## Login\n\n## Search\n\n## Fax\n\n## Print\n");
    world.change("T-002", |task| task["status"] = "completed".into());
    world.change("T-004", |task| task["status"] = "in_progress".into());
    let state = world.0.path().join(".forge/state.json");
    let mut now: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    now["active_locks"]["T-004"] = serde_json::json!({
        "task_id": "T-004", "agent": "claude", "files": [], "locked_at": "2026-12-28T00:00:00Z"
    });
    std::fs::write(&state, now.to_string()).unwrap();
    let finished = world.task("T-002");

    let (works, said) = world.plan(
        "# App\n\n## Login\nFiles: src/a.rs\n\n## Search\nFiles: src/b.rs\n\n\
         ## Print\nFiles: src/p.rs\n\n## Export\n",
    );
    assert!(works && said.contains("1 new, 3 already there"), "{said}");
    assert!(said.contains("T-001 has the files src/a.rs"), "{said}");
    assert!(said.contains("T-004 changed in the spec, but"), "{said}");
    assert!(said.contains("No longer in SPEC.md") && said.contains("as they are: T-003"));
    assert_eq!(world.task("T-001")["locked_files"][0], "src/a.rs");
    assert_eq!(world.task("T-002"), finished);
    assert_eq!(world.task("T-004")["locked_files"], serde_json::json!([]));
    assert_eq!(world.task("T-005")["title"], "Export");
    assert!(!world.0.path().join(".forge/tasks/T-006.json").exists());

    // The plan and the counts are those of all tasks.
    let plan = std::fs::read_to_string(world.0.path().join(".forge/plan.md")).unwrap();
    assert!(plan.contains("T-002") && plan.contains("T-005"), "{plan}");
    let now: serde_json::Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    assert_eq!(now["task_summary"]["total"], 5);
    assert_eq!(now["task_summary"]["completed"], 1);
}

#[test]
fn files_that_somebody_added_by_hand_do_not_go_without_a_word() {
    let spec = "# App\n\n## Login\nFiles: src/a.rs\n";
    let world = Planned::new(spec);
    world.change("T-001", |task| {
        task["locked_files"] = serde_json::json!(["src/a.rs", "src/by_hand.rs"]);
    });
    let before = world.files();
    let (works, said) = world.plan(spec);
    let line = "T-001 keeps files that SPEC.md does not name: src/by_hand.rs";
    assert!(works && said.contains(line), "{said}");
    assert!(world.files() == before, "{said}");

    let (works, said) = world.plan("# App\n\n## Login\nFiles: src/b.rs\n");
    let line = "T-001 has the files src/b.rs (before: src/a.rs, src/by_hand.rs)";
    assert!(works && said.contains(line), "{said}");
    assert_eq!(
        world.task("T-001")["locked_files"],
        serde_json::json!(["src/b.rs"])
    );
}

/// The openai brain finds other words each time. No request leaves the machine: the proxy is a closed
/// port, so a plan that turns to OpenAI fails with another text.
#[test]
fn where_forge_cannot_compare_it_adds_nothing_without_a_yes() {
    let spec = "# App\n\n## Login\n";
    let world = Planned::new(spec);
    assert!(world.forge(&["config", "brain", "openai"]).0);
    let openai = |args: &[&str]| {
        let output = world
            .command()
            .args(args)
            .env("OPENAI_API_KEY", "made-up")
            .env("HTTPS_PROXY", "http://127.0.0.1:1")
            .output()
            .unwrap();
        assert!(!output.status.success());
        String::from_utf8(output.stderr).unwrap()
    };
    let before = world.files();
    let said = openai(&["plan", "--generate"]);
    assert!(
        said.contains("1 tasks, 0 of them finished") && said.contains("--generate --add"),
        "{said}"
    );
    let said = openai(&["plan", "--generate", "--add"]);
    assert!(!said.contains("Nothing was added"), "{said}");
    assert!(world.files() == before);

    // And back: the open tasks have titles that no heading has.
    assert!(world.forge(&["config", "brain", "rule-based"]).0);
    world.change("T-001", |task| {
        task["title"] = "Build the login page".into();
        task["description"] = "A page with a form and a check".into();
    });
    let before = world.files();
    let (works, said) = world.plan(spec);
    assert!(!works && said.contains("Nothing was added"), "{said}");
    assert!(said.contains("No heading fits T-001"), "{said}");
    assert!(world.files() == before);
    let (works, said) = world.forge(&["plan", "--generate", "--add"]);
    assert!(works && said.contains("1 new"), "{said}");
}

#[test]
fn a_task_that_somebody_worded_anew_does_not_stop_a_second_plan() {
    let spec = "# App\n\n## Login\n\n## Search\n";
    for (title, description) in [
        ("Search", "My own words"),
        ("My search", "Implement: Search"),
    ] {
        let world = Planned::new(spec);
        world.change("T-002", |task| {
            task["title"] = title.into();
            task["description"] = description.into();
        });
        let before = world.task("T-002");
        let (works, said) = world.plan(&format!("{spec}\n## Export\n"));
        assert!(works && said.contains("1 new, 2 already there"), "{said}");
        assert_eq!(world.task("T-002"), before);
        assert_eq!(world.task("T-003")["title"], "Export");
        assert!(!world.0.path().join(".forge/tasks/T-004.json").exists());
    }

    // Its heading is gone too: the other task of that plan shows which brain made it.
    let world = Planned::new(spec);
    world.change("T-002", |task| task["description"] = "My own words".into());
    let before = world.task("T-002");
    let (works, said) = world.plan("# App\n\n## Login\n\n## Export\n");
    assert!(works && said.contains("1 new, 1 already there"), "{said}");
    assert!(said.contains("left as they are: T-002"), "{said}");
    assert_eq!(world.task("T-002"), before);
    assert_eq!(world.task("T-003")["title"], "Export");
    assert!(!world.0.path().join(".forge/tasks/T-004.json").exists());
}

/// A plan as a forge up to v1.10.0 left it: of a heading only its name came along.
fn as_of_v1_10(world: &Planned, ids: &[&str]) {
    for id in ids {
        world.change(id, |task| {
            task.as_object_mut().unwrap().remove("spec_text");
            task["acceptance_criteria"] = serde_json::json!([]);
            task["depends_on"] = serde_json::json!([]);
        });
    }
}

const LOGIN: &str = "## Login\nWith mail.\n\nAcceptance:\n- it locks\n\n";

#[test]
fn a_changed_text_is_named_and_taken_over_only_when_somebody_says_so() {
    let world = Planned::new(&format!("{LOGIN}## Cart\nItems.\n"));
    world.change("T-002", |task| task["description"] = "My own words".into());
    let cart = "## Cart\nDepends on: Login\nItems and the sum.\n\nAcceptance: the sum is right\n";
    let before = world.files();
    let (works, said) = world.plan(&format!("{LOGIN}{cart}"));
    assert!(
        works && said.contains("another text now for T-002."),
        "{said}"
    );
    assert!(said.contains("forge task text T-002 --keep"), "{said}");
    assert!(world.files() == before, "{said}");

    // Somebody works on it.
    world.change("T-002", |task| task["status"] = "in_progress".into());
    let before = world.files();
    let (works, said) = world.forge(&["task", "text", "T-002"]);
    assert!(!works && said.contains("when it is free again"), "{said}");
    assert!(world.files() == before);
    world.change("T-002", |task| task["status"] = "pending".into());

    let (works, said) = world.forge(&["task", "text", "T-002"]);
    assert!(
        works && said.contains("Before:") && said.contains("| Items."),
        "{said}"
    );
    let task = world.task("T-002");
    assert_eq!(task["spec_text"]["text"], "Items and the sum.");
    assert_eq!(task["acceptance_criteria"][0], "the sum is right");
    assert_eq!(task["depends_on"][0], "T-001");
    assert_eq!(task["description"], "My own words");
    let (works, said) = world.forge(&["task", "text", "T-002"]);
    assert!(works && said.contains("has this text already"), "{said}");
    let (_, said) = world.forge(&["plan", "--generate"]);
    assert!(!said.contains("another text"), "{said}");

    // It keeps its words, until the spec changes once more.
    world.plan(&format!("{LOGIN}{cart}And more.\n"));
    let (works, said) = world.forge(&["task", "text", "T-002", "--keep"]);
    assert!(works && said.contains("keeps its own words"), "{said}");
    assert_eq!(
        world.task("T-002")["spec_text"]["text"],
        "Items and the sum."
    );
    let (_, said) = world.forge(&["plan", "--generate"]);
    assert!(!said.contains("another text"), "{said}");
    let (_, said) = world.plan(&format!("{LOGIN}{cart}Even more.\n"));
    assert!(said.contains("another text now for T-002"), "{said}");

    // A finished one: its text is no work to do.
    world.change("T-002", |task| task["status"] = "completed".into());
    let (_, said) = world.forge(&["plan", "--generate"]);
    assert!(said.contains("that work is finished"), "{said}");
    let (works, said) = world.forge(&["task", "text", "T-002"]);
    assert!(!works && said.contains("a heading of its own"), "{said}");
    assert!(world.forge(&["task", "text", "T-002", "--keep"]).0);
    let (_, said) = world.forge(&["plan", "--generate"]);
    assert!(!said.contains("another text"), "{said}");
}

#[test]
fn a_plan_of_an_older_forge_takes_the_texts_when_asked() {
    let spec = format!("{LOGIN}## Cart\nDepends on: Login\nItems.\n\n## Bare\n");
    let world = Planned::new(&spec);
    as_of_v1_10(&world, &["T-001", "T-002", "T-003"]);
    world.change("T-001", |task| task["description"] = "My own words".into());
    let before = world.files();
    let (works, said) = world.plan(&spec);
    assert!(works && said.contains("0 new, 3 already there"), "{said}");
    assert!(
        said.contains("not in the task yet, for T-001, T-002."),
        "{said}"
    );
    assert!(world.files() == before, "{said}");

    let (works, said) = world.forge(&["task", "text", "T-001", "T-002"]);
    assert!(works && !said.contains("Before:"), "{said}");
    assert_eq!(world.task("T-001")["description"], "My own words");
    assert_eq!(world.task("T-001")["spec_text"]["text"], "With mail.");
    assert_eq!(world.task("T-002")["depends_on"][0], "T-001");
    let (_, said) = world.forge(&["plan", "--generate"]);
    assert!(!said.contains("not in the task yet"), "{said}");

    // An order that somebody made by hand stays while the spec names none.
    as_of_v1_10(&world, &["T-001"]);
    world.change("T-001", |task| {
        task["depends_on"] = serde_json::json!(["T-003"])
    });
    assert!(world.forge(&["task", "text", "T-001"]).0);
    assert_eq!(world.task("T-001")["depends_on"][0], "T-003");
    // And no task comes to wait for itself.
    let before = world.files();
    world.plan(&format!("{spec}Depends on: Cart\n"));
    let (works, said) = world.forge(&["task", "text", "T-003"]);
    assert!(!works && said.contains("would wait for"), "{said}");
    assert!(world.files() == before);

    // The openai brain gives its tasks a text of their own, so nothing is missing there.
    let world = Planned::new(LOGIN);
    as_of_v1_10(&world, &["T-001"]);
    world.change("T-001", |task| {
        task["description"] = "A page with a form".into()
    });
    let (works, said) = world.plan(LOGIN);
    assert!(works && !said.contains("not in the task yet"), "{said}");
}

#[test]
fn an_order_that_cannot_be_kept_ends_the_plan_before_anything_is_written() {
    let world = Planned::new(LOGIN);
    let before = world.files();
    for (cart, why) in [
        (
            "## Cart\nDepends on: Logn\n",
            "no heading of the spec is called \"Logn\"",
        ),
        (
            "## Cart\nDepends on: Pay\n## Pay\nDepends on: Cart\n",
            "circle",
        ),
    ] {
        let (works, said) = world.plan(&format!("{LOGIN}{cart}"));
        assert!(!works && said.contains(why), "{said}");
        assert!(world.files() == before, "{said}");
    }
    let (works, said) = world.plan(&format!("{LOGIN}## Cart\nDepends on: Login\n"));
    assert!(works, "{said}");
    assert_eq!(world.task("T-002")["depends_on"][0], "T-001");
    // The first one comes after a piece that has no task yet.
    let spec = "## Login\nDepends on: Mail\n## Cart\nDepends on: Login\n## Mail\n";
    std::fs::write(world.0.path().join("SPEC.md"), spec).unwrap();
    let (works, said) = world.forge(&["task", "text", "T-001"]);
    assert!(!works && said.contains("which has no task yet"), "{said}");

    // Without a spec, any text can say it about anything.
    std::fs::remove_file(world.0.path().join("SPEC.md")).unwrap();
    let readme = "# App\n\n## Install\nDepends on: numpy\n";
    std::fs::write(world.0.path().join("README.md"), readme).unwrap();
    let (works, said) = world.forge(&["plan", "--generate"]);
    assert!(works && said.contains("1 new"), "{said}");
}

#[test]
fn test_plan_show_template_after_init() {
    let dir = TempDir::new().unwrap();

    common::git()
        .args(["init"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    forge_cmd()
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "init",
            "--name",
            "PlanShow",
        ])
        .assert()
        .success();

    // Init creates a template plan.md, so `forge plan` should show it
    forge_cmd()
        .args(["--project", dir.path().to_str().unwrap(), "plan"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Master Plan"));
}

#[test]
fn test_sync_reconciles_state() {
    let dir = TempDir::new().unwrap();

    common::git()
        .args(["init"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    // Init + generate plan
    forge_cmd()
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "init",
            "--name",
            "SyncTest",
        ])
        .assert()
        .success();

    std::fs::write(
        dir.path().join("SPEC.md"),
        "# Spec\n\n## Feature A\nDo stuff\n\n## Feature B\nDo more\n\n## Feature C\nEven more\n",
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

    // Sync
    forge_cmd()
        .args(["--project", dir.path().to_str().unwrap(), "sync"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Sync complete"))
        .stdout(predicate::str::contains("3 total, 3 pending"));

    // Verify CLAUDE.md was generated (only when claude CLI is installed)
    let claude_available =
        std::process::Command::new(if cfg!(windows) { "where" } else { "which" })
            .arg("claude")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
    if claude_available {
        assert!(dir.path().join("CLAUDE.md").exists());
    }
}

#[test]
fn test_sync_releases_lock_on_completed_task() {
    let dir = TempDir::new().unwrap();

    common::git()
        .args(["init"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    forge_cmd()
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "init",
            "--name",
            "LockRelease",
        ])
        .assert()
        .success();

    std::fs::write(
        dir.path().join("SPEC.md"),
        "# Spec\n\n## Alpha\nBuild alpha\n",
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

    // Mark T-001 as Completed in its JSON file
    let task_path = dir.path().join(".forge/tasks/T-001.json");
    let raw = std::fs::read_to_string(&task_path).unwrap();
    let mut task: serde_json::Value = serde_json::from_str(&raw).unwrap();
    task["status"] = serde_json::json!("completed");
    std::fs::write(&task_path, serde_json::to_string_pretty(&task).unwrap()).unwrap();

    // Inject a stale lock for T-001 into state.json
    let state_path = dir.path().join(".forge/state.json");
    let raw = std::fs::read_to_string(&state_path).unwrap();
    let mut state: serde_json::Value = serde_json::from_str(&raw).unwrap();
    state["active_locks"]["T-001"] = serde_json::json!({
        "task_id": "T-001",
        "agent": "claude",
        "locked_at": "2026-01-01T00:00:00Z",
        "files": ["src/main.rs"]
    });
    std::fs::write(&state_path, serde_json::to_string_pretty(&state).unwrap()).unwrap();

    // Sync should release the orphaned lock
    forge_cmd()
        .args(["--project", dir.path().to_str().unwrap(), "sync"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Released orphaned lock for T-001"));

    // Verify the lock is gone
    let raw = std::fs::read_to_string(&state_path).unwrap();
    let state: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert!(
        state["active_locks"].as_object().unwrap().is_empty(),
        "lock should be released after sync"
    );
}

#[test]
fn test_sync_releases_lock_on_failed_task() {
    let dir = TempDir::new().unwrap();

    common::git()
        .args(["init"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    forge_cmd()
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "init",
            "--name",
            "LockReleaseFailed",
        ])
        .assert()
        .success();

    std::fs::write(
        dir.path().join("SPEC.md"),
        "# Spec\n\n## Gamma\nBuild gamma\n",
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

    // Mark T-001 as Failed in its JSON file
    let task_path = dir.path().join(".forge/tasks/T-001.json");
    let raw = std::fs::read_to_string(&task_path).unwrap();
    let mut task: serde_json::Value = serde_json::from_str(&raw).unwrap();
    task["status"] = serde_json::json!("failed");
    std::fs::write(&task_path, serde_json::to_string_pretty(&task).unwrap()).unwrap();

    // Inject a stale lock for T-001 into state.json
    let state_path = dir.path().join(".forge/state.json");
    let raw = std::fs::read_to_string(&state_path).unwrap();
    let mut state: serde_json::Value = serde_json::from_str(&raw).unwrap();
    state["active_locks"]["T-001"] = serde_json::json!({
        "task_id": "T-001",
        "agent": "claude",
        "locked_at": "2026-01-01T00:00:00Z",
        "files": ["src/main.rs"]
    });
    std::fs::write(&state_path, serde_json::to_string_pretty(&state).unwrap()).unwrap();

    // Sync should release the orphaned lock
    forge_cmd()
        .args(["--project", dir.path().to_str().unwrap(), "sync"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Released orphaned lock for T-001"));

    // Verify the lock is gone
    let raw = std::fs::read_to_string(&state_path).unwrap();
    let state: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert!(
        state["active_locks"].as_object().unwrap().is_empty(),
        "lock should be released after sync for failed task"
    );
}

#[test]
fn test_sync_keeps_lock_on_in_progress_task() {
    let dir = TempDir::new().unwrap();

    common::git()
        .args(["init"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    forge_cmd()
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "init",
            "--name",
            "LockKept",
        ])
        .assert()
        .success();

    std::fs::write(
        dir.path().join("SPEC.md"),
        "# Spec\n\n## Beta\nBuild beta\n",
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

    // Mark T-001 as InProgress
    let task_path = dir.path().join(".forge/tasks/T-001.json");
    let raw = std::fs::read_to_string(&task_path).unwrap();
    let mut task: serde_json::Value = serde_json::from_str(&raw).unwrap();
    task["status"] = serde_json::json!("in_progress");
    std::fs::write(&task_path, serde_json::to_string_pretty(&task).unwrap()).unwrap();

    // Inject a lock for T-001
    let state_path = dir.path().join(".forge/state.json");
    let raw = std::fs::read_to_string(&state_path).unwrap();
    let mut state: serde_json::Value = serde_json::from_str(&raw).unwrap();
    state["active_locks"]["T-001"] = serde_json::json!({
        "task_id": "T-001",
        "agent": "claude",
        "locked_at": "2026-01-01T00:00:00Z",
        "files": ["src/main.rs"]
    });
    std::fs::write(&state_path, serde_json::to_string_pretty(&state).unwrap()).unwrap();

    // Sync should keep the lock (task is still active)
    forge_cmd()
        .args(["--project", dir.path().to_str().unwrap(), "sync"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No stale locks"));

    // Verify the lock is still there
    let raw = std::fs::read_to_string(&state_path).unwrap();
    let state: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert!(
        state["active_locks"]
            .as_object()
            .unwrap()
            .contains_key("T-001"),
        "lock should be kept for in-progress task"
    );
}

#[test]
fn test_full_loop_init_plan_sync_status() {
    let dir = TempDir::new().unwrap();

    common::git()
        .args(["init"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    // Step 1: Init
    forge_cmd()
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "init",
            "--name",
            "LoopTest",
        ])
        .assert()
        .success();

    // Step 2: Create spec
    std::fs::write(
        dir.path().join("SPEC.md"),
        "# Full Loop Spec\n\n## Backend\nNode.js API\n\n## Frontend\nReact SPA\n",
    )
    .unwrap();

    // Step 3: Generate plan
    forge_cmd()
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "plan",
            "--generate",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Generated 2 tasks"));

    // Step 4: Sync (renders adapter configs)
    forge_cmd()
        .args(["--project", dir.path().to_str().unwrap(), "sync"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Sync complete"));

    // Step 5: Status shows tasks
    forge_cmd()
        .args(["--project", dir.path().to_str().unwrap(), "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("2 total"))
        .stdout(predicate::str::contains("2 ready"));

    // Step 6: Verify plan is readable
    forge_cmd()
        .args(["--project", dir.path().to_str().unwrap(), "plan"])
        .assert()
        .success()
        .stdout(predicate::str::contains("LoopTest — Master Plan"))
        .stdout(predicate::str::contains("Backend"))
        .stdout(predicate::str::contains("Frontend"));

    // Step 7: Verify events were logged
    let events = std::fs::read_to_string(dir.path().join(".forge/events.jsonl")).unwrap();
    let event_count = events.lines().count();
    assert!(
        event_count >= 3,
        "Expected at least 3 events (init + plan + sync), got {event_count}"
    );
}

#[test]
fn test_plan_generate_without_any_context_shows_error() {
    let dir = TempDir::new().unwrap();

    common::git()
        .args(["init"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    forge_cmd()
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "init",
            "--name",
            "NoSpec",
        ])
        .assert()
        .success();

    // No SPEC.md and no README.md → error with guidance
    forge_cmd()
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "plan",
            "--generate",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("No project context found"));
}

#[test]
fn test_plan_generate_from_readme_context() {
    let dir = TempDir::new().unwrap();

    common::git()
        .args(["init"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    forge_cmd()
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "init",
            "--name",
            "ContextPlan",
        ])
        .assert()
        .success();

    // Create a README with sections — no SPEC.md
    std::fs::write(
        dir.path().join("README.md"),
        "# ContextPlan\n\n## Authentication\nOAuth2 login flow\n\n## Dashboard\nReal-time metrics\n",
    )
    .unwrap();

    // Should gather README as context and generate tasks from it
    forge_cmd()
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "plan",
            "--generate",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("project context"))
        .stdout(predicate::str::contains("T-001"));

    // Verify task files were created
    assert!(dir.path().join(".forge/tasks/T-001.json").exists());
}

#[test]
fn test_init_detects_context_files() {
    let dir = TempDir::new().unwrap();

    common::git()
        .args(["init"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    // Create various context files
    std::fs::write(dir.path().join("SPEC.md"), "# Spec").unwrap();
    std::fs::write(dir.path().join("package.json"), "{}").unwrap();

    forge_cmd()
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "init",
            "--name",
            "ContextTest",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("SPEC.md").and(predicate::str::contains("package.json")));
}

/// The system stops the program in the middle of a write, as a power cut or `kill -9` can. CHANGELOG.md
/// is what it was, and the tasks are still there for the next try.
#[cfg(unix)]
#[test]
fn a_ship_that_is_stopped_while_it_writes_leaves_the_changelog_whole() {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    let world = Planned::new("# App\n\n## Login\n");
    world.change("T-001", |task| task["status"] = "completed".into());
    let changelog = world.0.path().join("CHANGELOG.md");
    let text = format!(
        "# Changelog\n\n## [1.0.0]\n\n{}",
        "- a line of history\n".repeat(20_000)
    );
    std::fs::write(&changelog, &text).unwrap();
    let before = world.files();
    let mut ship = common::forge_std();
    ship.args(["--project", world.0.path().to_str().unwrap(), "ship"]);
    // SAFETY: `setrlimit` may be called between fork and exec, and only reads what it is given.
    unsafe {
        ship.pre_exec(|| {
            // No file above 64 KiB, and the text has 400: the system ends the program there.
            for (what, most) in [(libc::RLIMIT_FSIZE, 64 * 1024), (libc::RLIMIT_CORE, 0)] {
                let limit = libc::rlimit {
                    rlim_cur: most,
                    rlim_max: most,
                };
                if libc::setrlimit(what, &limit) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let output = ship.output().unwrap();
    assert_eq!(output.status.signal(), Some(libc::SIGXFSZ));
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(said.contains("Login"), "{said}");
    assert!(std::fs::read_to_string(&changelog).unwrap() == text);
    assert!(world.files() == before);
    // The half file stays behind, and forge's own `git add` leaves it out.
    let left = std::fs::read_dir(world.0.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with(".CHANGELOG.md."))
        .collect::<Vec<_>>();
    assert!(
        left.len() == 1 && left[0].ends_with(".forge-tmp"),
        "{left:?}"
    );

    let (works, said) = world.forge(&["ship"]);
    assert!(works, "{said}");
    let now = std::fs::read_to_string(&changelog).unwrap();
    assert!(now.contains("Login") && now.ends_with(&text["# Changelog\n".len()..]));
}
