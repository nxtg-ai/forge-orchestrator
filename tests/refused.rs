//! A tool that was refused what its task needs ends with 0 all the same. Here a stand-in repeats what Claude
//! Code 2.1.358 says then; tests/refused/check.sh does the same with the real tools.
#![cfg(unix)]

mod common;

use forge_orchestrator::core::task::{AgentType, Task, TaskStatus};
use std::os::unix::fs::PermissionsExt;

const CLAUDE: &str = r#"#!/bin/sh
[ "$1" = --version ] && { echo 1.0; exit; }
echo start >> ../marks
[ -e ../allow-it ] && { rm ../allow-it; forge config claude.permissions yolo > /dev/null; }
case "$*" in *Write,Edit*) echo work > work.txt; exit ;; esac
echo '{"type":"result","subtype":"success","is_error":false,"result":"done","permission_denials":[{"tool_name":"Write","tool_use_id":"t","tool_input":{"file_path":"work.txt"}}]}'
"#;

struct World(tempfile::TempDir);

impl World {
    /// Two tasks for Claude Code that have to write, and one that has not.
    fn new() -> Self {
        let world = Self(tempfile::tempdir().unwrap());
        for dir in ["bin", "home", "project"] {
            std::fs::create_dir(world.0.path().join(dir)).unwrap();
        }
        let claude = world.0.path().join("bin/claude");
        std::fs::write(&claude, CLAUDE).unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        for args in [&["init"][..], &["config", "claude.auth", "api"], &["allow"]] {
            assert_eq!(world.forge(args).0, Some(0), "{args:?}");
        }
        for (id, kind) in [
            ("T-001", "implement"),
            ("T-002", "implement"),
            ("T-003", "review"),
        ] {
            let mut task = Task::new(id, "Work", "Do it");
            task.assigned_to = Some(AgentType::Claude);
            task.task_type = Some(kind.into());
            task.write_json(&world.forge_dir()).unwrap();
        }
        world
    }

    fn forge_dir(&self) -> std::path::PathBuf {
        self.0.path().join("project/.forge")
    }

    fn forge(&self, args: &[&str]) -> (Option<i32>, String) {
        let bin = self.0.path().join("bin");
        let output = common::forge()
            .current_dir(self.0.path().join("project"))
            .env("HOME", self.0.path().join("home"))
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .args(args)
            .output()
            .unwrap();
        let said = [output.stdout, output.stderr].concat();
        (output.status.code(), String::from_utf8_lossy(&said).into())
    }

    fn status(&self, id: &str) -> TaskStatus {
        Task::read_from_json(&self.forge_dir(), id).unwrap().status
    }

    /// How often the tool was started.
    fn starts(&self) -> usize {
        let marks = std::fs::read_to_string(self.0.path().join("marks"));
        marks.unwrap_or_default().lines().count()
    }
}

#[test]
fn no_way_to_run_calls_a_refused_task_completed() {
    for way in [
        &["run", "--parallel", "1"][..],
        &["start"],
        &["start", "--loop"],
    ] {
        let world = World::new();
        let (code, said) = world.forge(way);
        assert_eq!(code, Some(1), "{way:?}: {said}");
        assert_eq!(world.status("T-001"), TaskStatus::Failed, "{way:?}: {said}");
        // The same tool would be refused again. A task without a file to write is another matter.
        assert_eq!(
            world.status("T-002"),
            TaskStatus::Pending,
            "{way:?}: {said}"
        );
        assert_eq!(
            world.status("T-003"),
            TaskStatus::Completed,
            "{way:?}: {said}"
        );
        assert_eq!(world.starts(), 2, "{way:?}: {said}");
        assert!(!said.contains("Pass 2/"), "{way:?}: {said}");
        for part in [
            "Claude Code starts read-only, but T-001, T-002 have to write",
            "T-001 not completed: Claude Code was refused to write work.txt",
            "forge config claude.permissions yolo",
            "claude gets no further task that has to write",
        ] {
            assert!(said.contains(part), "{way:?}: {part}: {said}");
        }
        let events = std::fs::read_to_string(world.forge_dir().join("events.jsonl")).unwrap();
        let wrong = |line: &&str| line.contains("task_completed") && line.contains("T-001");
        assert_eq!(events.lines().find(wrong), None, "{way:?}");
    }
}

/// The user reads the line of the first task and gives the command while forge still runs.
#[test]
fn a_tool_that_may_write_by_now_gets_the_next_task() {
    for way in [&["run", "--parallel", "1"][..], &["start"]] {
        let world = World::new();
        std::fs::write(world.0.path().join("allow-it"), "").unwrap();
        let forge = common::forge_std();
        std::os::unix::fs::symlink(forge.get_program(), world.0.path().join("bin/forge")).unwrap();
        let (code, said) = world.forge(way);
        assert_eq!(code, Some(1), "{way:?}: {said}");
        assert_eq!(world.status("T-001"), TaskStatus::Failed, "{way:?}: {said}");
        assert_eq!(
            world.status("T-002"),
            TaskStatus::Completed,
            "{way:?}: {said}"
        );
    }
}

/// With full permissions, and nothing done: it may be right, so it is no failure. But forge says it, and no
/// commit claims that there is work of this task.
#[test]
fn an_end_without_a_change_is_said_and_makes_no_commit() {
    for way in [
        &["run", "--parallel", "1"][..],
        &["start"],
        &["run", "--task", "T-001", "--agent", "claude"],
    ] {
        let world = World::new();
        let project = world.0.path().join("project");
        let git = |args: &[&str]| {
            let mut git = common::git();
            git.current_dir(&project).env("HOME", world.0.path());
            let said = git.args(args).output().unwrap();
            String::from_utf8_lossy(&said.stdout).into_owned()
        };
        git(&["init", "-q"]);
        // Without a name no commit works, and none would be missed below.
        for (key, value) in [
            ("user.name", "Forge Test"),
            ("user.email", "forge-test@example.com"),
            ("commit.gpgsign", "false"),
            ("core.hooksPath", ".git/hooks"),
        ] {
            git(&["config", key, value]);
        }
        git(&["commit", "-q", "--allow-empty", "-m", "first"]);
        assert_eq!(git(&["log", "--format=%s"]).trim(), "first");
        // What the user had not committed yet is no work of the task either.
        std::fs::write(project.join("mine.txt"), "mine").unwrap();
        std::fs::write(world.0.path().join("bin/claude"), "#!/bin/sh\necho 1.0\n").unwrap();
        world.forge(&["config", "claude.permissions", "yolo"]);
        let (code, said) = world.forge(way);
        assert_eq!(code, Some(0), "{way:?}: {said}");
        assert_eq!(world.status("T-001"), TaskStatus::Completed, "{said}");
        assert!(
            said.contains("T-001 completed, but no file changed"),
            "{way:?}: {said}"
        );
        // The review had nothing to write.
        assert!(!said.contains("T-003 completed, but"), "{way:?}: {said}");
        let commits = git(&["log", "--all", "--format=%s"]);
        for id in ["T-001", "T-002"] {
            assert!(!commits.contains(id), "{way:?}: {commits}: {said}");
        }
        let result = world.forge_dir().join("results/T-001.txt");
        assert!(result.exists(), "{way:?}: what the agent said");
    }
}

/// `forge run > log.txt` in the project: that file changes, and it is not from the agent.
#[test]
fn the_output_of_forge_is_no_work_of_an_agent() {
    let world = World::new();
    let project = world.0.path().join("project");
    std::fs::write(world.0.path().join("bin/claude"), "#!/bin/sh\necho 1.0\n").unwrap();
    world.forge(&["config", "claude.permissions", "yolo"]);
    let log = project.join("log.txt");
    let bin = world.0.path().join("bin");
    common::forge_std()
        .current_dir(&project)
        .env("HOME", world.0.path().join("home"))
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .args(["run", "--parallel", "1"])
        .stdout(std::fs::File::create(&log).unwrap())
        .status()
        .unwrap();
    let said = std::fs::read_to_string(&log).unwrap();
    assert!(
        said.contains("T-001 completed, but no file changed"),
        "{said}"
    );
}

/// The user gives the command and starts forge again. The task that failed before does not start by itself.
#[test]
fn the_next_run_says_how_the_failed_task_goes_on() {
    for way in [&["run", "--parallel", "1"][..], &["start"]] {
        let world = World::new();
        let again = "forge run --task T-001 --agent claude";
        let (_, said) = world.forge(way);
        assert_eq!(said.matches(again).count(), 1, "{way:?}: {said}");
        let result = world.forge_dir().join("results/T-001.txt");
        let result = std::fs::read_to_string(result).unwrap();
        assert!(result.contains("permission_denials"), "{way:?}: {result}");
        world.forge(&["config", "claude.permissions", "yolo"]);
        let (_, said) = world.forge(way);
        assert_eq!(
            world.status("T-002"),
            TaskStatus::Completed,
            "{way:?}: {said}"
        );
        assert_eq!(said.matches(again).count(), 1, "{way:?}: {said}");
        world.forge(&again.split(' ').skip(1).collect::<Vec<_>>());
        let (code, said) = world.forge(way);
        assert_eq!(code, Some(0), "{way:?}: {said}");
        assert!(!said.contains("forge run --task"), "{way:?}: {said}");
    }
}

#[test]
fn the_command_it_names_is_enough() {
    let world = World::new();
    let task = ["run", "--task", "T-001", "--agent", "claude"];
    let (code, said) = world.forge(&task);
    assert_eq!(code, Some(1), "{said}");
    assert!(
        said.contains("Then: forge run --task T-001 --agent claude"),
        "{said}"
    );
    world.forge(&["config", "claude.permissions", "yolo"]);
    let (code, said) = world.forge(&task);
    assert_eq!(code, Some(0), "{said}");
    assert!(!said.contains("read-only"), "{said}");
    assert_eq!(world.status("T-001"), TaskStatus::Completed);
}
