//! Before a project starts agents, the user says yes to it: once, and again when it asks for more. The
//! programs forge could start are stand-ins that leave a line in a file.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

mod common;

struct World {
    root: tempfile::TempDir,
    project: PathBuf,
}

impl World {
    /// A project with one task that came with a `.forge/` of its own: this user never ran `forge init`.
    fn foreign() -> Self {
        let root = tempfile::TempDir::new().unwrap();
        let project = root.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(root.path().join("bin")).unwrap();
        for name in ["npm", "claude", "codex", "agy"] {
            let marks = root.path().join("marks");
            // `--version` is how forge finds the tools. An agent that leaves nothing has not done its task.
            let text = format!(
                "#!/bin/sh\n[ \"$1\" = --version ] && echo 1.0 && exit\necho work >> work.txt\n\
                 echo {name} \"$*\" >> '{}'\n",
                marks.display()
            );
            let file = root.path().join("bin").join(name);
            std::fs::write(&file, text).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let world = Self { root, project };
        world.forge(&["init"], true);
        world.add_task("T-001");
        std::fs::remove_dir_all(world.root.path().join("home/.forge")).unwrap();
        world
    }

    fn add_task(&self, id: &str) {
        let task = forge_orchestrator::core::task::Task::new(id, "A task", "Do it");
        task.write_json(&self.project.join(".forge")).unwrap();
    }

    fn set_state(&self, change: impl FnOnce(&mut serde_json::Value)) {
        let file = self.project.join(".forge/state.json");
        let text = std::fs::read_to_string(&file).unwrap();
        let mut state = serde_json::from_str(&text).unwrap();
        change(&mut state);
        std::fs::write(file, state.to_string()).unwrap();
    }

    /// Runs forge without a terminal; what it said.
    fn forge(&self, args: &[&str], works: bool) -> String {
        let output = common::forge()
            .current_dir(&self.project)
            .env("HOME", self.root.path().join("home"))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.root.path().join("bin").display()),
            )
            .args(args)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.success(), works, "{args:?}: {said}");
        said
    }

    /// What was started since the last call.
    fn started(&self) -> String {
        let marks = self.root.path().join("marks");
        let text = std::fs::read_to_string(&marks).unwrap_or_default();
        let _ = std::fs::remove_file(marks);
        text
    }
}

const RUN: [&str; 5] = ["run", "--task", "T-001", "--agent", "claude"];

#[test]
fn a_foreign_project_starts_nothing_until_it_is_allowed() {
    let world = World::foreign();
    for args in [
        &RUN[..],
        &["run"],
        &["start", "--i-accept-subscription-risk"],
    ] {
        let said = world.forge(args, false);
        assert!(said.contains("allow"), "{said}");
        // An AI tool often reads this, and would run the command it is given.
        assert!(said.contains("the user's decision"), "{said}");
        assert!(said.contains("1 open task"), "{said}");
        assert_eq!(world.started(), "", "{args:?}");
    }
    // Looking is free.
    world.forge(&["status"], true);
    world.forge(&["run", "--dry-run"], true);
    assert_eq!(world.started(), "");

    let said = world.forge(&["allow"], true);
    assert!(said.contains("claude: permissions safe"), "{said}");
    world.forge(&RUN, true);
    assert!(world.started().contains("claude"));

    // More tasks are no new question. Taking the yes back is one.
    world.add_task("T-002");
    world.forge(&["run", "--task", "T-002", "--agent", "claude"], true);
    assert!(world.started().contains("claude"));
    world.forge(&["allow", "--remove"], true);
    world.add_task("T-001");
    world.forge(&RUN, false);
    assert_eq!(world.started(), "");

    // It can be taken back when the project is broken or gone.
    world.forge(&["allow"], true);
    std::fs::remove_dir_all(world.project.join(".forge")).unwrap();
    let said = world.forge(&["allow", "--remove"], true);
    assert!(said.contains("No longer allowed"), "{said}");
}

/// Files of the project could be the yes when the user's home folder lies in it.
#[test]
fn a_home_folder_in_the_project_holds_no_yes() {
    let world = World::foreign();
    for home in [world.project.clone(), world.project.join("home")] {
        std::fs::create_dir_all(&home).unwrap();
        let output = common::forge()
            .current_dir(&world.project)
            .env("HOME", &home)
            .arg("allow")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && said.contains("lies in this project"),
            "{said}"
        );
    }
}

#[test]
fn a_project_that_asks_for_more_is_asked_about_again() {
    let world = World::foreign();
    world.forge(&["allow"], true);
    world.set_state(|s| s["agent_permissions"]["claude"] = "yolo".into());
    let said = world.forge(&RUN, false);
    assert!(said.contains("claude.permissions: safe -> yolo"), "{said}");
    assert_eq!(world.started(), "");
    // Another agent's setting is no reason to ask about this one.
    world.set_state(|s| {
        s["agent_permissions"] = serde_json::json!({"codex": "yolo"});
    });
    world.forge(&RUN, true);
    assert!(!world.started().contains("dangerously"));

    // The user's own `forge config` is a yes, and so is `forge allow`.
    world.forge(&["config", "claude.permissions", "yolo"], true);
    world.add_task("T-001");
    world.forge(&RUN, true);
    assert!(world.started().contains("--dangerously-skip-permissions"));
}

#[test]
fn config_in_a_foreign_project_is_no_yes_to_its_tasks() {
    let world = World::foreign();
    world.forge(&["config", "claude.permissions", "yolo"], true);
    world.forge(&RUN, false);
    assert_eq!(world.started(), "");
}

#[test]
fn a_state_file_that_cannot_be_read_starts_nothing() {
    let world = World::foreign();
    world.forge(&["allow"], true);
    for broken in ["", "{", "[]"] {
        std::fs::write(world.project.join(".forge/state.json"), broken).unwrap();
        for args in [&RUN[..], &["run"], &["start"], &["dashboard"]] {
            let said = world.forge(args, false);
            assert!(said.contains("state.json"), "{broken:?} {args:?}: {said}");
        }
        assert_eq!(world.started(), "");
    }
}

#[test]
fn agy_trusts_only_an_allowed_project() {
    let world = World::foreign();
    let settings = world
        .root
        .path()
        .join("home/.gemini/antigravity-cli/settings.json");
    world.forge(&["sync"], true);
    assert!(!settings.exists());
    world.forge(&["allow"], true);
    world.forge(&["sync"], true);
    let text = std::fs::read_to_string(settings).unwrap();
    assert!(text.contains("project"), "{text}");
}

/// The yes belongs to one place on this machine, not to a name inside the project.
#[test]
fn a_copy_of_an_allowed_project_is_another_project() {
    let world = World::foreign();
    world.forge(&["allow"], true);
    let copy = world.root.path().join("copy");
    std::fs::rename(&world.project, &copy).unwrap();
    std::os::unix::fs::symlink(&copy, &world.project).unwrap();
    world.forge(&RUN, false);
    assert_eq!(world.started(), "");
}
