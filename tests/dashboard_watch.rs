//! A project alone never starts a program. `forge dashboard --watch` only shows the tasks, and everything
//! that starts agents or the project's own checks needs the user's yes first. Runs the real binary, the
//! dashboard in a pseudo-terminal; the programs it could start are stand-ins that leave a line in a file.
#![cfg(unix)]

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod common;

/// The programs the dashboard started in the first seconds, and what it drew. `answer` is typed at once,
/// for the question before it.
fn started(root: &Path, flags: &[&str], answer: &str) -> (String, String) {
    dashboard(root, flags, answer, Duration::from_secs(5))
}

/// The same where something has to start, with time for a busy machine.
fn starts(root: &Path, answer: &str) -> (String, String) {
    dashboard(root, &[], answer, Duration::from_secs(40))
}

fn dashboard(root: &Path, flags: &[&str], answer: &str, wait: Duration) -> (String, String) {
    let marks = root.join("marks");
    let _ = std::fs::remove_file(&marks);
    let size = PtySize {
        rows: 40,
        cols: 120,
        pixel_width: 0,
        pixel_height: 0,
    };
    let pty = native_pty_system().openpty(size).unwrap();
    let mut cmd = CommandBuilder::new(common::forge_std().get_program());
    for (key, value) in common::test_env() {
        cmd.env(key, value);
    }
    cmd.env(
        "PATH",
        format!("{}:/usr/bin:/bin", root.join("bin").display()),
    );
    cmd.env("TERM", "xterm-256color");
    cmd.cwd(root.join("project"));
    cmd.arg("dashboard");
    cmd.args(flags);
    let mut child = pty.slave.spawn_command(cmd).unwrap();
    drop(pty.slave);
    let mut keys = pty.master.take_writer().unwrap();
    let mut screen = pty.master.try_clone_reader().unwrap();
    let drawn = Arc::new(Mutex::new(Vec::new()));
    let all = drawn.clone();
    let reader = std::thread::spawn(move || {
        let mut part = [0; 4096];
        while let Ok(n @ 1..) = screen.read(&mut part) {
            all.lock().unwrap().extend_from_slice(&part[..n]);
        }
    });
    let text = || String::from_utf8_lossy(&drawn.lock().unwrap()).into_owned();
    keys.write_all(answer.as_bytes()).unwrap();
    // Forge itself is there when it asks or draws; the answer alone is on the screen before that.
    let end = Instant::now() + Duration::from_secs(40);
    while Instant::now() < end && !text().contains("Allow it?") && !text().contains('\u{1b}') {
        std::thread::sleep(Duration::from_millis(50));
    }
    // The tasks are read again every two seconds, and that is when a check would start.
    let end = Instant::now() + wait;
    while Instant::now() < end && !marks.exists() {
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = keys.write_all(b"q");
    std::thread::sleep(Duration::from_millis(500));
    let _ = child.kill();
    let _ = child.wait();
    drop(keys);
    drop(pty.master);
    let marks = std::fs::read_to_string(&marks).unwrap_or_default();
    reader.join().unwrap();
    (marks, text())
}

/// A project of this user whose one task is done, with a test script. Forge would run that next, if the
/// user has `allowed` it.
fn finished_project(allowed: bool) -> (tempfile::TempDir, std::path::PathBuf) {
    let root = tempfile::TempDir::new().unwrap();
    let project = root.path().join("project");
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    for name in ["npm", "claude", "codex", "agy"] {
        let text = format!(
            "#!/bin/sh\necho {name} \"$*\" >> '{}/marks'\n",
            root.path().display()
        );
        std::fs::write(bin.join(name), text).unwrap();
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(bin.join(name), mode).unwrap();
    }
    let script = r#"{"name":"x","scripts":{"test":"true"}}"#;
    std::fs::write(project.join("package.json"), script).unwrap();
    let forge = |args: &[&str]| {
        common::forge()
            .current_dir(&project)
            .args(args)
            .assert()
            .success()
    };
    forge(&["init"]);
    forge(&["config", "claude.auth", "api"]);
    if allowed {
        forge(&["allow"]);
    }

    let forge_dir = project.join(".forge");
    let mut task = forge_orchestrator::core::task::Task::new("T-001", "A task", "Done");
    task.status = forge_orchestrator::core::task::TaskStatus::Completed;
    task.write_json(&forge_dir).unwrap();
    (root, project)
}

#[test]
fn watch_starts_nothing_whatever_the_project_says() {
    let (root, project) = finished_project(true);
    let forge_dir = project.join(".forge");
    let mut task =
        forge_orchestrator::core::task::Task::read_from_json(&forge_dir, "T-001").unwrap();

    // The control: without --watch the same project does start its checks.
    let (marks, screen) = starts(root.path(), "");
    assert!(
        marks.contains("npm --no-workspaces test"),
        "{marks}\n{screen}"
    );

    let (marks, screen) = started(root.path(), &["--watch"], "");
    assert!(screen.contains("T-001"), "{screen}");
    assert_eq!(marks, "", "all tasks done");

    // A project that asks for the agents' own programs, with a task to do and one running.
    let state = std::fs::read_to_string(forge_dir.join("state.json")).unwrap();
    let mut state: serde_json::Value = serde_json::from_str(&state).unwrap();
    state["dashboard_mode"] = "pty".into();
    std::fs::write(forge_dir.join("state.json"), state.to_string()).unwrap();
    // Also when the user has allowed all of that.
    let mut allow = common::forge();
    allow.current_dir(&project).arg("allow").assert().success();
    task.status = forge_orchestrator::core::task::TaskStatus::InProgress;
    task.write_json(&forge_dir).unwrap();
    let (marks, screen) = started(root.path(), &["--watch"], "");
    assert!(screen.contains("T-001"), "{screen}");
    assert_eq!(marks, "", "dashboard_mode pty");
    let left = std::fs::read_to_string(forge_dir.join("tasks/T-001.json")).unwrap();
    assert!(
        left.contains("in_progress"),
        "the running task was reset: {left}"
    );
}

#[test]
fn the_dashboard_asks_before_it_starts_a_foreign_project() {
    let (root, project) = finished_project(true);
    let forge = |args: &[&str]| {
        common::forge()
            .current_dir(&project)
            .args(args)
            .assert()
            .success()
    };
    forge(&["allow", "--remove"]);
    let (marks, screen) = started(root.path(), &[], "n\r");
    assert!(screen.contains("Allow it?"), "{screen}");
    assert!(
        screen.contains("check: npm test -- --run") && screen.contains("test: true"),
        "{screen}"
    );
    assert_eq!(marks, "", "{screen}");
    // With --pty the agents act on their own, whatever the settings say.
    let (marks, screen) = started(root.path(), &["--pty"], "n\r");
    assert!(
        screen.contains("claude: its own program, acts without asking you"),
        "{screen}"
    );
    assert_eq!(marks, "", "{screen}");

    let (marks, screen) = starts(root.path(), "y\r");
    assert!(marks.contains("npm"), "{marks}\n{screen}");

    // Another test script is a new question, and the old and the new one are shown.
    let script = r#"{"name":"x","scripts":{"test":"node new.js"}}"#;
    std::fs::write(project.join("package.json"), script).unwrap();
    let (marks, screen) = started(root.path(), &[], "\r");
    assert!(
        screen.contains("test: true -> test: node new.js"),
        "{screen}"
    );
    assert_eq!(marks, "", "{screen}");
}

/// `forge init` is a yes to the agents. Checks that lie in the folder already are asked about once.
#[test]
fn init_is_no_yes_to_checks_that_are_there_already() {
    let (root, _) = finished_project(false);
    let (marks, screen) = started(root.path(), &[], "n\r");
    assert!(screen.contains("new check: npm test"), "{screen}");
    assert!(!screen.contains("claude.auth:"), "{screen}");
    assert_eq!(marks, "", "{screen}");
}
