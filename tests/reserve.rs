//! Two tasks that name the same file never run side by side, however they are started. The agents are
//! stand-ins: each marks the file as busy while it works and writes down when it was busy already.
#![cfg(unix)]

use forge_orchestrator::core::state::StateManager;
use forge_orchestrator::core::task::{AgentType, Task, TaskStatus};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

mod common;

/// The key of a task (`key=a` in its title) stands for the file it works on. As a program of its own
/// (claude without a prompt) it waits for prompts and touches the signal file when done.
const AGENT: &str = r#"#!/bin/sh
[ "$1" = --version ] && { echo 1.0; exit; }
work() {
  id=$(printf '%s' "$1" | grep -o 'T-[0-9]*' | head -1)
  key=$(printf '%s' "$1" | grep -o 'key=[a-z]*' | head -1)
  if mkdir "$ROOT/busy-$key" 2>/dev/null; then
    echo "start $id" >> "$ROOT/marks"
    sleep "${WORK:-0.5}"
    rmdir "$ROOT/busy-$key"
    echo "end $id" >> "$ROOT/marks"
  else
    echo "OVERLAP $id" >> "$ROOT/marks"
  fi
}
case "$*" in
  *key=*) work "$*" ;;
  *)
    echo 'shift+tab to cycle'
    while IFS= read -r line; do
      case "$line" in *key=*) ;; *) continue ;; esac
      work "$line"
      signal=$(printf '%s' "$line" | grep -o '[^ ]*/signals/[^ ]*[.]complete' | head -1)
      mkdir -p "${signal%/*}" && touch "$signal"
      echo 'shift+tab to cycle'
    done ;;
esac
"#;

struct World {
    root: tempfile::TempDir,
    project: PathBuf,
}

impl World {
    fn new() -> Self {
        let root = tempfile::TempDir::new().unwrap();
        let project = root.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(root.path().join("bin")).unwrap();
        for name in ["claude", "codex"] {
            let file = root.path().join("bin").join(name);
            std::fs::write(&file, AGENT).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let world = Self { root, project };
        for args in [
            &["init"][..],
            &["config", "claude.auth", "api"],
            &["config", "codex.auth", "api"],
            &["allow"],
        ] {
            let output = world.command(args).output().unwrap();
            assert!(output.status.success(), "{args:?}: {}", said(&output));
        }
        world
    }

    /// Two tasks on one file in two spellings, for two agents, and one on another file.
    fn with_overlap() -> Self {
        let world = Self::new();
        world.task("T-001", "key=a", AgentType::Claude, &["src/a.rs"]);
        world.task("T-002", "key=a", AgentType::Codex, &["./src/../src/a.rs"]);
        world.task("T-003", "key=b", AgentType::Codex, &["src/b.rs"]);
        world
    }

    fn task(&self, id: &str, key: &str, agent: AgentType, files: &[&str]) {
        let mut task = Task::new(id, format!("Work {key}"), "Do it");
        task.assigned_to = Some(agent);
        task.locked_files = files.iter().map(|f| f.to_string()).collect();
        task.write_json(&self.project.join(".forge")).unwrap();
    }

    fn status(&self, id: &str) -> TaskStatus {
        Task::read_from_json(&self.project.join(".forge"), id)
            .unwrap()
            .status
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = common::forge_std();
        cmd.current_dir(&self.project)
            .args(args)
            .env("HOME", self.root.path().join("home"))
            .env("PATH", self.path())
            .env("ROOT", self.root.path())
            .env("FORGE_CLAIM_WAIT_SECS", "1");
        cmd
    }

    fn path(&self) -> String {
        format!("{}:/usr/bin:/bin", self.root.path().join("bin").display())
    }

    fn marks(&self) -> String {
        std::fs::read_to_string(self.root.path().join("marks")).unwrap_or_default()
    }

    /// Each of the three tasks ran once, and no two at a time on one file.
    fn all_ran_apart(&self, said: &str) {
        let marks = self.marks();
        assert!(!marks.contains("OVERLAP"), "{marks}\n{said}");
        for id in ["T-001", "T-002", "T-003"] {
            assert_eq!(
                marks.matches(&format!("end {id}")).count(),
                1,
                "{marks}\n{said}"
            );
            assert_eq!(self.status(id), TaskStatus::Completed, "{id}: {said}");
        }
        let state = std::fs::read_to_string(self.project.join(".forge/state.json")).unwrap();
        let state: serde_json::Value = serde_json::from_str(&state).unwrap();
        // The dashboard goes on with tasks of its own that check the work (V-001).
        let held = state["active_locks"].as_object().unwrap();
        let ours: Vec<_> = held.keys().filter(|id| id.starts_with("T-")).collect();
        assert!(ours.is_empty(), "all free again: {ours:?}");
    }

    /// One call to a fresh MCP server; the text of the answer.
    fn mcp(&self, tool: &str, arguments: serde_json::Value) -> String {
        let mut child = self
            .command(&["mcp"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;
        let call = serde_json::json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": tool, "arguments": arguments }
        });
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, "{init}\n{call}").unwrap();
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        text.lines().last().unwrap_or_default().to_string()
    }

    fn claim(&self, id: &str) -> String {
        self.mcp(
            "forge_claim_task",
            serde_json::json!({"task_id": id, "agent": "claude"}),
        )
    }

    /// Runs the dashboard in a terminal until all three tasks are done.
    fn dashboard(&self, flags: &[&str]) -> String {
        let size = PtySize {
            rows: 50,
            cols: 200,
            pixel_width: 0,
            pixel_height: 0,
        };
        let pty = native_pty_system().openpty(size).unwrap();
        let mut cmd = CommandBuilder::new(common::forge_std().get_program());
        for (key, value) in common::test_env() {
            cmd.env(key, value);
        }
        cmd.env("HOME", self.root.path().join("home"));
        cmd.env("PATH", self.path());
        cmd.env("ROOT", self.root.path());
        cmd.env("TERM", "xterm-256color");
        // Long enough for an agent program to be ready while the other task still works.
        cmd.env("WORK", "4");
        cmd.cwd(&self.project);
        cmd.arg("dashboard");
        cmd.args(flags);
        let mut child = pty.slave.spawn_command(cmd).unwrap();
        drop(pty.slave);
        let mut keys = pty.master.take_writer().unwrap();
        // With --pty it asks once more: the agents act on their own there.
        keys.write_all(b"y\r").unwrap();
        let mut screen = pty.master.try_clone_reader().unwrap();
        let reader = std::thread::spawn(move || {
            let mut all = Vec::new();
            screen.read_to_end(&mut all).ok();
            String::from_utf8_lossy(&all).into_owned()
        });
        let end = Instant::now() + Duration::from_secs(90);
        let done = |id| self.status(id) == TaskStatus::Completed;
        while Instant::now() < end && !["T-001", "T-002", "T-003"].into_iter().all(done) {
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_millis(300));
        child.kill().ok();
        child.wait().ok();
        drop(keys);
        drop(pty.master);
        reader.join().unwrap()
    }
}

fn said(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr)
}

#[test]
fn a_run_of_all_tasks_keeps_them_apart_and_ends() {
    let world = World::with_overlap();
    let output = world.command(&["run", "--parallel", "3"]).output().unwrap();
    let said = said(&output);
    assert!(output.status.success(), "{said}");
    world.all_ran_apart(&said);
    let waits = "T-002 waits for src/a.rs held by T-001";
    assert_eq!(said.matches(waits).count(), 1, "said once: {said}");
    assert!(!said.contains("name no files"), "{said}");
}

#[test]
fn forge_start_keeps_them_apart_and_ends() {
    let world = World::with_overlap();
    let output = world
        .command(&["start", "--i-accept-subscription-risk"])
        .output()
        .unwrap();
    let said = said(&output);
    assert!(output.status.success(), "{said}");
    world.all_ran_apart(&said);
}

#[test]
fn the_dashboard_keeps_them_apart() {
    let world = World::with_overlap();
    let screen = world.dashboard(&[]);
    world.all_ran_apart(&screen);
}

#[test]
fn the_dashboard_with_agent_programs_keeps_them_apart() {
    let world = World::with_overlap();
    let screen = world.dashboard(&["--pty"]);
    world.all_ran_apart(&screen);
}

#[test]
fn a_claim_keeps_every_other_way_out() {
    let world = World::with_overlap();
    let first = world.claim("T-001");
    assert!(first.contains("claimed by claude"), "{first}");
    let second = world.claim("T-002");
    assert!(second.contains("held by T-001"), "{second}");
    assert_eq!(world.status("T-002"), TaskStatus::Pending);

    let output = world
        .command(&["run", "--task", "T-002", "--agent", "codex"])
        .output()
        .unwrap();
    assert!(
        said(&output).contains("locked by task T-001"),
        "{}",
        said(&output)
    );

    // A run does what it can, waits for the claim, and ends with a code of its own.
    let output = world.command(&["run"]).output().unwrap();
    let text = said(&output);
    assert_eq!(output.status.code(), Some(3), "{text}");
    assert!(text.contains("forge sync --give-back T-001"), "{text}");
    assert!(text.contains("T-002 did not start"), "{text}");
    assert_eq!(
        world.status("T-001"),
        TaskStatus::Assigned,
        "it stays claimed"
    );
    assert_eq!(world.status("T-003"), TaskStatus::Completed);
    assert!(!world.marks().contains("T-002"), "{}", world.marks());

    // A plain sync does not free it. The user's word does.
    let output = world.command(&["sync"]).output().unwrap();
    assert!(output.status.success(), "{}", said(&output));
    assert_eq!(world.status("T-001"), TaskStatus::Assigned);
    assert!(world.claim("T-002").contains("held by T-001"));
    let output = world
        .command(&["sync", "--give-back", "T-001"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", said(&output));
    let output = world.command(&["run"]).output().unwrap();
    assert!(output.status.success(), "{}", said(&output));
    world.all_ran_apart(&said(&output));
}

#[test]
fn forge_start_ends_too_when_only_a_claim_is_in_the_way() {
    let world = World::with_overlap();
    world.claim("T-001");
    let output = world
        .command(&["start", "--i-accept-subscription-risk"])
        .output()
        .unwrap();
    let said = said(&output);
    assert_eq!(output.status.code(), Some(3), "{said}");
    assert!(said.contains("forge sync --give-back T-001"), "{said}");
    assert_eq!(world.status("T-002"), TaskStatus::Pending, "{said}");
}

#[test]
fn of_two_processes_that_race_for_a_file_one_wins() {
    for round in 0..8 {
        let world = World::with_overlap();
        let racers: Vec<_> = [("T-001", "claude"), ("T-002", "codex")]
            .map(|(id, agent)| {
                world
                    .command(&["run", "--task", id, "--agent", agent])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .into_iter()
            .map(|child| said(&child.wait_with_output().unwrap()))
            .collect();
        let marks = world.marks();
        assert!(
            !marks.contains("OVERLAP"),
            "round {round}: {marks}\n{racers:?}"
        );
        // One after the other is fine, as when the second starts late on a busy machine.
        assert!(marks.contains("end"), "round {round}: {marks}\n{racers:?}");
    }
}

#[test]
fn a_late_write_of_the_state_keeps_the_locks_of_others() {
    let world = World::with_overlap();
    let state = StateManager::new(world.project.join(".forge"));
    // `forge config` reads, a task takes its file, `forge config` writes.
    let read_before = state.load().unwrap();
    let files = vec!["src/a.rs".to_string()];
    state
        .lock_files("T-001", AgentType::Claude, files.clone())
        .unwrap();
    state.save(&read_before).unwrap();
    assert_eq!(state.load().unwrap().active_locks["T-001"].files, files);
}

#[test]
fn a_second_forge_leaves_the_work_of_the_first_alone() {
    let world = World::with_overlap();
    let first = world
        .command(&["run", "--task", "T-001", "--agent", "claude"])
        .env("WORK", "4")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let mut first = first.unwrap();
    wait_for(|| world.marks().contains("start T-001"));
    let output = world.command(&["run"]).output().unwrap();
    first.wait().unwrap();
    assert!(output.status.success(), "{}", said(&output));
    world.all_ran_apart(&said(&output));
}

#[test]
fn what_a_forge_had_is_free_when_it_is_gone() {
    for with_sync in [false, true] {
        let world = World::with_overlap();
        let mut first = world
            .command(&["run", "--task", "T-001", "--agent", "claude"])
            .env("WORK", "60")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        wait_for(|| world.marks().contains("start T-001"));
        // The whole group, as when a terminal closes: forge has no chance to clean up.
        let group = format!("-{}", first.id());
        Command::new("kill")
            .args(["-9", "--", &group])
            .status()
            .unwrap();
        first.wait().unwrap();
        assert_eq!(world.status("T-001"), TaskStatus::InProgress);
        std::fs::remove_dir(world.root.path().join("busy-key=a")).unwrap();

        if with_sync {
            let output = world.command(&["sync"]).output().unwrap();
            assert!(said(&output).contains("T-001 was left behind"));
            assert_eq!(world.status("T-001"), TaskStatus::Pending);
        }
        let output = world.command(&["run"]).output().unwrap();
        assert!(output.status.success(), "{}", said(&output));
        world.all_ran_apart(&said(&output));
    }
}

fn wait_for(there: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !there() {
        assert!(Instant::now() < end, "it never came");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn tasks_that_name_no_files_are_named_once_at_the_start() {
    let world = World::new();
    for n in 1..=7 {
        world.task(&format!("T-00{n}"), "key=x", AgentType::Claude, &[]);
    }
    world.task("T-008", "key=y", AgentType::Claude, &["src/y.rs"]);
    let output = world.command(&["run", "--parallel", "2"]).output().unwrap();
    let text = said(&output);
    let line = "7 of 8 open tasks name no files, so forge cannot see whether they overlap: \
                T-001, T-002, T-003, T-004, T-005 and 2 more";
    assert_eq!(text.matches(line).count(), 1, "{text}");
    let output = world.command(&["run", "--parallel", "1"]).output().unwrap();
    assert!(
        !said(&output).contains("name no files"),
        "{}",
        said(&output)
    );

    world.task("T-009", "key=x", AgentType::Claude, &[]);
    let claim = world.claim("T-009");
    assert!(claim.contains("names no files"), "{claim}");
}

#[test]
fn a_spec_can_name_the_files_of_a_task() {
    let world = World::new();
    let spec = |files: &str| {
        let text = format!("# App\n\n## Login\nA form.\nFiles: {files}\n\n## Search\nA list.\n");
        std::fs::write(world.project.join("SPEC.md"), text).unwrap();
        let output = world.command(&["plan", "--generate"]).output().unwrap();
        (output.status.success(), said(&output))
    };
    for out in ["../other/a.rs", "/etc/hosts", "src/../../a.rs"] {
        let (works, said) = spec(&format!("src/a.rs, {out}"));
        assert!(!works && said.contains("must stay inside"), "{out}: {said}");
    }
    let (works, said) = spec("`src/a.rs`, src/form/");
    assert!(works, "{said}");
    let forge_dir = world.project.join(".forge");
    let files = |id| Task::read_from_json(&forge_dir, id).unwrap().locked_files;
    assert_eq!(files("T-001"), ["src/a.rs", "src/form/"]);
    assert!(files("T-002").is_empty());
}
