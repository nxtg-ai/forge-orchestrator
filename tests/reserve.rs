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
trap '' HUP # it does not end only because its terminal does
work() {
  id=$(printf '%s' "$1" | grep -o '[A-Z]-[0-9][0-9]*' | head -1)
  key=$(printf '%s' "$1" | grep -o 'key=[a-z]*' | head -1)
  if mkdir "$ROOT/busy-$key" 2>/dev/null; then
    echo $$ > "$ROOT/pid-$id"
    printf '%s' "$1" > "$ROOT/told-$id"
    echo "start $id" >> "$ROOT/marks"
    # It says that it is done, and works on.
    case "$key" in key=early | key=stay) printf '%s\n' \
      '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}' \
      '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"forge_complete_task","arguments":{"task_id":"'"$id"'"}}}' |
      "$FORGE" mcp >/dev/null 2>&1 ;;
    esac
    # Until the test lets it go on, or for a time.
    case "$key" in
      key=gate | key=stay) while [ -d "$ROOT" ] && [ ! -e "$ROOT/go" ]; do sleep 0.1; done ;;
      *) sleep "${WORK:-0.5}" ;;
    esac
    rmdir "$ROOT/busy-$key"
    echo "end $id" >> "$ROOT/marks"
  else
    echo "OVERLAP $id" >> "$ROOT/marks"
  fi
}
case "$*" in
  *key=fail*) echo failed >> "$ROOT/marks"; exit 7 ;;
  *key=*) work "$*" ;;
  *)
    echo 'shift+tab to cycle'
    while IFS= read -r line; do
      case "$line" in *key=*) ;; *) continue ;; esac
      signal=$(printf '%s' "$line" | grep -o '[^ ]*/signals/[^ ]*[.]complete' | head -1)
      # It says that it is done, and works on. Its prompt can stay on the screen; another line tells.
      case "$line" in *key=tell*)
        printf '\033[2J\033[Hshift+tab to cycle - esc to interrupt\n'
        mkdir -p "${signal%/*}" && touch "$signal" ;;
      esac
      work "$line"
      case "$line" in *key=tell*) printf '\033[2J\033[H' ;; *) mkdir -p "${signal%/*}" && touch "$signal" ;; esac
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
            &["config", "claude.permissions", "yolo"],
            &["config", "codex.permissions", "yolo"],
            &["allow"],
        ] {
            let output = world.run(args);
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

    /// The first task can start only when the second is done.
    fn needs(&self, id: &str, other: &str) {
        let forge_dir = self.project.join(".forge");
        let mut task = Task::read_from_json(&forge_dir, id).unwrap();
        task.depends_on = vec![other.into()];
        task.write_json(&forge_dir).unwrap();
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
            .env("FORGE", common::forge_std().get_program())
            .env("FORGE_CLAIM_WAIT_SECS", "4");
        cmd
    }

    /// Runs forge to its end. One that never ends is stopped, and the test fails.
    fn run(&self, args: &[&str]) -> Output {
        let mut cmd = self.command(args);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = cmd.spawn().unwrap();
        let id = child.id().to_string();
        let (ended, wait) = std::sync::mpsc::channel();
        let limit = std::thread::spawn(move || {
            let hangs = wait.recv_timeout(Duration::from_secs(90)).is_err();
            if hangs {
                Command::new("kill").args(["-9", &id]).status().unwrap();
            }
            hangs
        });
        let output = child.wait_with_output().unwrap();
        ended.send(()).ok();
        assert!(!limit.join().unwrap(), "{args:?} hangs: {}", said(&output));
        output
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
        assert!(ours.is_empty(), "all free again: {ours:?}\n{marks}\n{said}");
    }

    /// One call to a fresh MCP server; the text of the answer.
    fn mcp(&self, tool: &str, arguments: serde_json::Value) -> String {
        self.mcp_calls(&[(tool, arguments)]).remove(0)
    }

    /// The answers of one server to these calls.
    fn mcp_calls(&self, calls: &[(&str, serde_json::Value)]) -> Vec<String> {
        let mut child = self
            .command(&["mcp"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, "{init}").unwrap();
        for (i, (tool, arguments)) in calls.iter().enumerate() {
            let call = serde_json::json!({
                "jsonrpc": "2.0", "id": i + 2, "method": "tools/call",
                "params": { "name": tool, "arguments": arguments }
            });
            writeln!(stdin, "{call}").unwrap();
        }
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let answers: Vec<String> = text.lines().skip(1).map(String::from).collect();
        assert_eq!(answers.len(), calls.len(), "{text}");
        answers
    }

    fn claim(&self, id: &str) -> String {
        self.mcp(
            "forge_claim_task",
            serde_json::json!({"task_id": id, "agent": "claude"}),
        )
    }

    /// Runs the dashboard in a terminal until all three tasks are done.
    fn dashboard(&self, flags: &[&str]) -> String {
        let done = |id| self.status(id) == TaskStatus::Completed;
        self.dashboard_until(flags, || ["T-001", "T-002", "T-003"].into_iter().all(done))
    }

    /// Runs the dashboard in a terminal until `there`, then quits it with its own key.
    fn dashboard_until(&self, flags: &[&str], there: impl Fn() -> bool) -> String {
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
        cmd.env("FORGE", common::forge_std().get_program());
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
        while Instant::now() < end && !there() {
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_millis(300));
        keys.write_all(b"q").unwrap();
        let begin = Instant::now();
        while begin.elapsed() < Duration::from_secs(90) && child.try_wait().unwrap().is_none() {
            std::thread::sleep(Duration::from_millis(50));
        }
        let quit = child.try_wait().unwrap().is_some();
        eprintln!("the dashboard took {:?} to quit", begin.elapsed());
        child.kill().ok();
        child.wait().ok();
        drop(keys);
        drop(pty.master);
        let said = reader.join().unwrap();
        assert!(quit, "it did not quit: {said}");
        said
    }
}

fn said(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr)
}

#[test]
fn a_run_of_all_tasks_keeps_them_apart_and_ends() {
    let world = World::with_overlap();
    let output = world.run(&["run", "--parallel", "3"]);
    let said = said(&output);
    assert!(output.status.success(), "{said}");
    world.all_ran_apart(&said);
    let waits = "T-002 waits for src/a.rs held by T-001";
    assert_eq!(said.matches(waits).count(), 1, "said once: {said}");
    // In one round, whatever the speed of the machine.
    let at = |text| said.find(text).unwrap();
    assert!(
        at("T-003 started") < at("T-001 completed"),
        "the next one started: {said}"
    );
    assert!(!said.contains("name no files"), "{said}");
}

#[test]
fn forge_start_keeps_them_apart_and_ends() {
    let world = World::with_overlap();
    let output = world.run(&["start", "--i-accept-subscription-risk"]);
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

/// The agent writes the file that says "done" and works on. The next task on the same file waits until its
/// prompt is back.
#[test]
fn the_dashboard_waits_for_the_prompt_of_an_agent_that_says_done() {
    let world = World::new();
    world.task("T-001", "key=tell", AgentType::Claude, &["src/a.rs"]);
    world.task("T-002", "key=tell", AgentType::Codex, &["src/a.rs"]);
    world.task("T-003", "key=b", AgentType::Codex, &["src/b.rs"]);
    let screen = world.dashboard(&["--pty"]);
    world.all_ran_apart(&screen);
}

/// It is closed in that time: what the agent said counts.
#[test]
fn a_dashboard_that_closes_keeps_what_an_agent_in_a_terminal_said() {
    let world = World::new();
    world.task("T-001", "key=tell", AgentType::Claude, &["src/a.rs"]);
    world.dashboard_until(&["--pty"], || world.marks().contains("start T-001"));
    assert_eq!(world.status("T-001"), TaskStatus::Completed);
    assert!(!world.marks().contains("end"), "it was still at work");
}

#[test]
fn a_claim_keeps_every_other_way_out() {
    let world = World::with_overlap();
    let first = world.claim("T-001");
    assert!(first.contains("claimed by claude"), "{first}");
    let second = world.claim("T-002");
    assert!(second.contains("held by T-001"), "{second}");
    assert_eq!(world.status("T-002"), TaskStatus::Pending);

    let output = world.run(&["run", "--task", "T-002", "--agent", "codex"]);
    assert!(
        said(&output).contains("locked by task T-001"),
        "{}",
        said(&output)
    );

    assert_eq!(output.status.code(), Some(3));

    // Its record cannot be moved away under it.
    let output = world.run(&["ship"]);
    assert!(!output.status.success() && said(&output).contains("T-001"));

    // A run does what it can, waits for the claim, and ends with a code of its own.
    let begin = Instant::now();
    let output = world.run(&["run"]);
    assert!(begin.elapsed() > Duration::from_secs(4), "it waited");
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
    let output = world.run(&["sync"]);
    assert!(output.status.success(), "{}", said(&output));
    assert_eq!(world.status("T-001"), TaskStatus::Assigned);
    assert!(world.claim("T-002").contains("held by T-001"));
    let output = world.run(&["sync", "--give-back", "T-001"]);
    assert!(output.status.success(), "{}", said(&output));
    let output = world.run(&["run"]);
    assert!(output.status.success(), "{}", said(&output));
    world.all_ran_apart(&said(&output));
}

#[test]
fn forge_start_ends_too_when_only_a_claim_is_in_the_way() {
    let world = World::with_overlap();
    world.claim("T-001");
    let begin = Instant::now();
    let output = world.run(&["start", "--i-accept-subscription-risk"]);
    assert!(begin.elapsed() > Duration::from_secs(4), "it waited");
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

    // And the mark a task was finished with.
    state.unlock_files("T-001").unwrap();
    world.claim("T-001");
    let before = state.load().unwrap();
    world.mcp(
        "forge_complete_task",
        serde_json::json!({"task_id": "T-001"}),
    );
    let marks = state.load().unwrap().done_marks;
    assert!(marks.contains_key("T-001"));
    state.save(&before).unwrap();
    assert_eq!(state.load().unwrap().done_marks, marks);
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
    let output = world.run(&["run"]);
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
            let output = world.run(&["sync"]);
            assert!(said(&output).contains("T-001 was left behind"));
            assert_eq!(world.status("T-001"), TaskStatus::Pending);
        }
        let output = world.run(&["run"]);
        assert!(output.status.success(), "{}", said(&output));
        world.all_ran_apart(&said(&output));
    }
}

#[test]
fn an_agent_that_outlives_its_forge_keeps_its_files() {
    let world = World::with_overlap();
    let mut first = world
        .command(&["run", "--task", "T-001", "--agent", "claude"])
        .env("WORK", "4")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for(|| world.marks().contains("start T-001"));
    first.kill().unwrap(); // only forge
    first.wait().unwrap();
    let output = world.run(&["run"]);
    let text = said(&output);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("held by T-001"), "{text}");
    let marks = world.marks();
    assert!(!marks.contains("OVERLAP"), "{marks}");
    assert!(marks.contains("end T-002"), "{marks}");
}

#[test]
fn an_agent_that_says_done_and_works_on_keeps_its_files() {
    let world = World::new();
    world.task("T-001", "key=early", AgentType::Claude, &["src/a.rs"]);
    world.task("T-002", "key=early", AgentType::Codex, &["src/a.rs"]);
    world.task("T-003", "key=early", AgentType::Codex, &["src/a.rs"]);
    let output = world.run(&["run", "--parallel", "3"]);
    assert!(output.status.success(), "{}", said(&output));
    world.all_ran_apart(&said(&output));
}

/// The mark in the answer to a claim.
fn mark_of(claim: &str) -> String {
    let (_, after) = claim.split_once("Claim mark: ").expect(claim);
    let mark = after.split('.').next().unwrap().to_string();
    assert_eq!(mark.len(), 12, "{claim}");
    mark
}

/// Every call goes to a server of its own, as after a lost connection, and always with one agent's name.
#[test]
fn the_mark_tells_two_sessions_of_the_same_agent_apart() {
    for rounds in [1, 2] {
        let world = World::new();
        world.task("T-001", "key=a", AgentType::Claude, &["src/a.rs"]);
        let done = |more: serde_json::Value| {
            let mut arguments = serde_json::json!({"task_id": "T-001"});
            for (key, value) in more.as_object().unwrap() {
                arguments[key] = value.clone();
            }
            world.mcp("forge_complete_task", arguments)
        };
        let mut old = Vec::new();
        for _ in 0..rounds {
            old.push(mark_of(&world.claim("T-001")));
            assert!(
                world
                    .run(&["sync", "--give-back", "T-001"])
                    .status
                    .success()
            );
        }
        // Nobody has it now. A mark that does not stand is refused then too.
        let late = done(serde_json::json!({"claim": old[0]}));
        assert!(late.contains("Nothing was changed"), "{late}");
        assert_eq!(world.status("T-001"), TaskStatus::Pending);

        let mark = mark_of(&world.claim("T-001"));
        let mut said = Vec::new();
        for late in [
            serde_json::json!({}),
            serde_json::json!({"agent": "claude"}),
            serde_json::json!({"claim": old[0]}),
            serde_json::json!({"claim": old[rounds - 1], "agent": "claude"}),
            serde_json::json!({"claim": "000000000000"}),
            // A field that is filled in with nothing says nothing.
            serde_json::json!({"claim": ""}),
            serde_json::json!({"claim": "  ", "agent": "claude"}),
        ] {
            let answer = done(late.clone());
            assert!(answer.contains("Nothing was changed"), "{late}: {answer}");
            assert!(answer.contains("--give-back T-001"), "{late}: {answer}");
            assert_eq!(world.status("T-001"), TaskStatus::Assigned, "{late}");
            said.push(answer);
        }
        // Nothing that an agent can ask for shows the mark that stands.
        for tool in ["forge_get_state", "forge_get_tasks", "forge_get_events"] {
            said.push(world.mcp(tool, serde_json::json!({})));
        }
        for file in ["state.json", "events.jsonl", "tasks/T-001.json"] {
            said.push(std::fs::read_to_string(world.project.join(".forge").join(file)).unwrap());
        }
        assert!(said.iter().all(|text| !text.contains(&mark)), "{said:?}");
        let state: serde_json::Value = serde_json::from_str(&said[10]).unwrap();
        let sum = state["active_locks"]["T-001"]["mark"].as_str().unwrap();
        let late = done(serde_json::json!({"claim": sum}));
        assert!(late.contains("Nothing was changed"), "{late}");
        assert!(said[7].contains("active_locks") && said[7].contains("src/a.rs"));

        let now = done(serde_json::json!({"claim": mark, "result_summary": "one"}));
        assert_eq!(world.status("T-001"), TaskStatus::Completed, "{now}");
        // The same agent may say it again, for its summary. The late one still may not.
        assert!(world.run(&["config", "codex.auth", "api"]).status.success());
        let now = done(serde_json::json!({"claim": mark, "result_summary": "two"}));
        assert!(!now.contains("Nothing was changed"), "{now}");
        let late = done(serde_json::json!({"claim": old[0], "result_summary": "late"}));
        assert!(late.contains("Nothing was changed"), "{late}");
        let tasks = world.mcp("forge_get_tasks", serde_json::json!({}));
        assert!(tasks.contains("two") && !tasks.contains("late"), "{tasks}");
    }
}

/// Where the user gave nothing back, a report needs no mark, and a wrong one still does not pass.
#[test]
fn a_report_without_a_mark_counts_as_long_as_nothing_was_given_back() {
    let world = World::new();
    world.task("T-001", "key=a", AgentType::Claude, &[]);
    let done = |arguments| world.mcp("forge_complete_task", arguments);
    world.claim("T-001");
    let wrong = done(serde_json::json!({"task_id": "T-001", "claim": "000000000000"}));
    assert!(wrong.contains("Nothing was changed"), "{wrong}");
    assert_eq!(world.status("T-001"), TaskStatus::Assigned);
    let now = done(serde_json::json!({"task_id": "T-001"}));
    assert_eq!(world.status("T-001"), TaskStatus::Completed, "{now}");
}

/// The connection that made the claim is known by itself, also after a give-back.
#[test]
fn the_connection_that_claimed_needs_no_mark() {
    let world = World::new();
    for (id, given_back) in [("T-001", false), ("T-002", true)] {
        world.task(id, "key=a", AgentType::Claude, &[]);
        if given_back {
            world.claim(id);
            assert!(world.run(&["sync", "--give-back", id]).status.success());
        }
        let claim = serde_json::json!({"task_id": id, "agent": "claude"});
        let done = serde_json::json!({"task_id": id, "claim": ""});
        let said = world.mcp_calls(&[("forge_claim_task", claim), ("forge_complete_task", done)]);
        assert_eq!(world.status(id), TaskStatus::Completed, "{said:?}");
    }
}

/// An agent that forge started reports through a server of its own. That one claimed nothing.
#[test]
fn an_agent_of_forge_needs_no_mark_after_a_give_back() {
    let world = World::new();
    world.task("T-001", "key=gate", AgentType::Claude, &[]);
    // The agent of this one says nothing. Forge ends the task by itself.
    world.task("T-002", "key=b", AgentType::Claude, &[]);
    world.claim("T-002");
    assert!(
        world
            .run(&["sync", "--give-back", "T-002"])
            .status
            .success()
    );
    let old = mark_of(&world.claim("T-001"));
    assert!(
        world
            .run(&["sync", "--give-back", "T-001"])
            .status
            .success()
    );
    let mut run = world
        .command(&["run"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for(|| world.marks().contains("start T-001"));
    let late = world.mcp(
        "forge_complete_task",
        serde_json::json!({"task_id": "T-001", "claim": old}),
    );
    assert!(late.contains("Nothing was changed"), "{late}");
    let now = world.mcp(
        "forge_complete_task",
        serde_json::json!({"task_id": "T-001", "agent": "claude", "claim": ""}),
    );
    assert_eq!(world.status("T-001"), TaskStatus::Completed, "{now}");
    std::fs::write(world.root.path().join("go"), "").unwrap();
    assert!(run.wait().unwrap().success());
    // Both are done, so the give-back is over.
    assert_eq!(world.status("T-002"), TaskStatus::Completed);
    let state = StateManager::new(world.project.join(".forge"));
    assert!(state.load().unwrap().given_back.is_empty());
}

/// v1.9.1 wrote no marks. A claim of its time ends as it did then; the next one has a mark.
#[test]
fn a_state_of_v1_9_1_with_a_task_given_back_works() {
    let world = World::new();
    let forge_dir = world.project.join(".forge");
    let old_state = |locks: serde_json::Value| {
        let path = forge_dir.join("state.json");
        let mut state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        state["given_back"] = serde_json::json!({"T-001": "claude"});
        state["active_locks"] = locks;
        std::fs::write(&path, state.to_string()).unwrap();
    };
    let done = |arguments| world.mcp("forge_complete_task", arguments);

    // Claimed and reported while this version takes over.
    world.task("T-001", "key=a", AgentType::Claude, &[]);
    let mut task = Task::read_from_json(&forge_dir, "T-001").unwrap();
    task.status = TaskStatus::Assigned;
    task.write_json(&forge_dir).unwrap();
    old_state(serde_json::json!({"T-001": {
        "task_id": "T-001", "agent": "claude", "files": [], "locked_at": "2026-12-28T00:00:00Z"
    }}));
    let now = done(serde_json::json!({"task_id": "T-001", "agent": "claude"}));
    assert_eq!(world.status("T-001"), TaskStatus::Completed, "{now}");

    // Claimed under this version, and then v1.9.1 wrote the state: it knows no marks.
    world.task("T-001", "key=a", AgentType::Claude, &[]);
    let mark = mark_of(&world.claim("T-001"));
    old_state(serde_json::json!({"T-001": {
        "task_id": "T-001", "agent": "claude", "files": [], "locked_at": "2026-12-28T00:00:00Z"
    }}));
    let now = done(serde_json::json!({"task_id": "T-001", "claim": mark}));
    assert_eq!(world.status("T-001"), TaskStatus::Completed, "{now}");

    // Given back under v1.9.1, claimed under this one.
    world.task("T-001", "key=a", AgentType::Claude, &[]);
    old_state(serde_json::json!({}));
    let mark = mark_of(&world.claim("T-001"));
    let late = done(serde_json::json!({"task_id": "T-001", "agent": "claude"}));
    assert!(late.contains("Nothing was changed"), "{late}");
    let now = done(serde_json::json!({"task_id": "T-001", "claim": mark}));
    assert_eq!(world.status("T-001"), TaskStatus::Completed, "{now}");
}

#[test]
fn a_late_report_does_not_end_the_claim_of_another() {
    let world = World::with_overlap();
    let call = |tool, arguments| world.mcp(tool, arguments);
    let done = |agent: Option<&str>| {
        let mut arguments = serde_json::json!({"task_id": "T-001"});
        if let Some(agent) = agent {
            arguments["agent"] = agent.into();
        }
        call("forge_complete_task", arguments)
    };
    world.claim("T-001");
    let output = world.run(&["sync", "--give-back", "T-001"]);
    assert!(output.status.success(), "{}", said(&output));
    let codex = serde_json::json!({"task_id": "T-001", "agent": "codex"});
    assert!(call("forge_claim_task", codex).contains("claimed by codex"));

    // Another server, but it says who it is.
    let late = done(Some("claude"));
    assert!(late.contains("codex has it now"), "{late}");
    assert_eq!(world.status("T-001"), TaskStatus::Assigned);
    let other = serde_json::json!({"task_id": "T-002", "agent": "claude"});
    assert!(call("forge_claim_task", other).contains("held by T-001"));

    // Claude gets it once more. Now it is claude's to finish.
    let output = world.run(&["sync", "--give-back", "T-001"]);
    assert!(output.status.success(), "{}", said(&output));
    let claim = world.claim("T-001");
    assert!(claim.contains("claimed by claude"));
    let late = done(Some("codex"));
    assert!(late.contains("claude has it now"), "{late}");
    let now = call(
        "forge_complete_task",
        serde_json::json!({"task_id": "T-001", "agent": "claude", "claim": mark_of(&claim)}),
    );
    assert_eq!(world.status("T-001"), TaskStatus::Completed, "{now}");
}

#[test]
fn ship_waits_for_a_claim_of_v1_8_9_without_files() {
    let world = World::new();
    world.task("T-001", "key=a", AgentType::Claude, &[]);
    let forge_dir = world.project.join(".forge");
    let mut task = Task::read_from_json(&forge_dir, "T-001").unwrap();
    task.status = TaskStatus::Assigned; // it wrote no lock for it
    task.write_json(&forge_dir).unwrap();
    let output = world.run(&["ship"]);
    assert!(!output.status.success() && said(&output).contains("T-001"));
    assert_eq!(world.status("T-001"), TaskStatus::Assigned, "still there");
}

#[test]
fn a_dashboard_that_is_closed_takes_its_agents_with_it() {
    let world = World::new();
    world.task("T-001", "key=gate", AgentType::Claude, &["src/a.rs"]);
    world.dashboard_until(&[], || world.marks().contains("start T-001"));
    assert_eq!(world.status("T-001"), TaskStatus::Pending);
    let pid = std::fs::read_to_string(world.root.path().join("pid-T-001")).unwrap();
    wait_for(|| {
        let mut is_there = Command::new("kill");
        is_there.args(["-0", pid.trim()]).stderr(Stdio::null());
        !is_there.status().unwrap().success()
    });
    assert!(!world.marks().contains("end"), "{}", world.marks());
    let state = std::fs::read_to_string(world.project.join(".forge/state.json")).unwrap();
    assert!(!state.contains("\"holder\""), "{state}");
}

#[test]
fn a_run_does_not_wait_for_work_that_frees_nothing() {
    let world = World::new();
    world.task("T-001", "key=a", AgentType::Claude, &["src/a.rs"]);
    world.task("T-002", "key=a", AgentType::Claude, &["src/a.rs"]);
    world.task("T-003", "key=gate", AgentType::Codex, &["src/b.rs"]);
    world.claim("T-001");
    let mut other = world
        .command(&["run", "--task", "T-003", "--agent", "codex"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for(|| world.marks().contains("start T-003"));
    for args in [
        &["run"][..],
        &["start", "--i-accept-subscription-risk", "--agent", "claude"],
    ] {
        let output = world.run(args);
        let text = said(&output);
        assert_eq!(output.status.code(), Some(3), "{args:?}: {text}");
        assert!(text.contains("--give-back T-001"), "{args:?}: {text}");
    }
    assert_eq!(world.status("T-003"), TaskStatus::InProgress);
    std::fs::write(world.root.path().join("go"), "").unwrap();
    assert!(other.wait().unwrap().success());
}

#[test]
fn a_task_that_another_agent_takes_is_not_done() {
    let world = World::new();
    world.task("T-001", "key=gate", AgentType::Claude, &[]);
    world.task("T-002", "key=b", AgentType::Claude, &[]);
    let start = world
        .command(&["start", "--i-accept-subscription-risk", "--agent", "claude"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for(|| world.marks().contains("start T-001"));
    let claim = serde_json::json!({"task_id": "T-002", "agent": "codex"});
    let claim = world.mcp("forge_claim_task", claim);
    assert!(claim.contains("claimed by codex"), "{claim}");
    std::fs::write(world.root.path().join("go"), "").unwrap();
    let output = start.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(3), "{}", said(&output));
}

#[test]
fn a_loop_keeps_to_what_it_was_asked_for() {
    let world = World::new();
    let start = ["start", "--i-accept-subscription-risk", "--loop"];
    world.task("T-001", "key=a", AgentType::Codex, &[]);
    let forge_dir = world.project.join(".forge");
    let mut task = Task::read_from_json(&forge_dir, "T-001").unwrap();
    task.status = TaskStatus::Failed;
    task.write_json(&forge_dir).unwrap();
    world.task("T-002", "key=b", AgentType::Claude, &[]);
    let output = world.run(&[&start[..], &["--agent", "claude"]].concat());
    assert_eq!(output.status.code(), Some(0), "{}", said(&output));
    assert_eq!(world.status("T-001"), TaskStatus::Failed, "not its task");

    // A tool that is not there: it cannot begin, so it does not go round either.
    let output = world.run(&[&start[..], &["--agent", "gemini"]].concat());
    let text = said(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(text.contains("is not installed"), "{text}");
    assert!(!text.contains("Waiting 30s"), "{text}");
    assert_eq!(world.status("T-001"), TaskStatus::Failed, "not its task");

    std::fs::remove_dir_all(&forge_dir).unwrap();
    let output = world.run(&start);
    assert_eq!(output.status.code(), Some(1), "{}", said(&output));
}

/// While `run` looks at what is in its way, T-001 comes to its end. It has to start T-002 then.
fn the_way_becomes_free_at_the_look(world: &World, run: &mut Command) {
    let root = world.root.path();
    let run = run
        .env("FORGE_TEST_LOOK", root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for(|| world.marks().contains("start T-001"));
    std::fs::write(root.join("stop"), "").unwrap();
    wait_for(|| root.join("looking").exists());
    std::fs::write(root.join("go"), "").unwrap();
    wait_for(|| world.marks().contains("end T-001"));
    // Forge ends the task now, or as soon as the look is over: both are right.
    let end = Instant::now() + Duration::from_secs(10);
    let is_free = || {
        let state = std::fs::read_to_string(world.project.join(".forge/state.json")).unwrap();
        !state.contains("\"T-001\"") && world.status("T-001") == TaskStatus::Completed
    };
    while Instant::now() < end && !is_free() {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::fs::write(root.join("look-on"), "").unwrap();
    let output = run.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", said(&output));
    assert_eq!(world.status("T-002"), TaskStatus::Completed);
}

#[test]
fn forge_start_goes_on_when_the_way_becomes_free_at_that_moment() {
    let world = World::new();
    world.task("T-001", "key=gate", AgentType::Codex, &[]);
    world.task("T-002", "key=b", AgentType::Claude, &[]);
    world.needs("T-002", "T-001");
    let mut start = world.command(&["start", "--i-accept-subscription-risk"]);
    the_way_becomes_free_at_the_look(&world, &mut start);
}

#[test]
fn forge_run_goes_on_when_the_way_becomes_free_at_that_moment() {
    for by_files in [true, false] {
        let world = World::new();
        let files: &[&str] = if by_files { &["src/a.rs"] } else { &[] };
        world.task("T-001", "key=gate", AgentType::Codex, files);
        world.task("T-002", "key=b", AgentType::Claude, files);
        if !by_files {
            world.needs("T-002", "T-001");
        }
        let mut other = world
            .command(&["run", "--task", "T-001", "--agent", "codex"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        wait_for(|| world.marks().contains("start T-001"));
        the_way_becomes_free_at_the_look(&world, &mut world.command(&["run"]));
        assert!(other.wait().unwrap().success());
    }
}

#[test]
fn a_loop_keeps_the_tasks_of_its_first_pass() {
    let world = World::new();
    world.task("T-001", "key=fail", AgentType::Claude, &[]);
    let start = world
        .command(&[
            "start",
            "--i-accept-subscription-risk",
            "--loop",
            "--agent",
            "claude",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // It failed and is pending again; the next pass is half a minute away.
    wait_for(|| world.marks().contains("failed"));
    wait_for(|| world.status("T-001") == TaskStatus::Pending);
    let claim = serde_json::json!({"task_id": "T-001", "agent": "codex"});
    let claim = world.mcp("forge_claim_task", claim);
    assert!(claim.contains("claimed by codex"), "{claim}");
    let output = start.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(3), "{}", said(&output));
}

#[test]
fn what_an_agent_reported_as_done_stays_done_when_the_dashboard_closes() {
    let world = World::new();
    world.task("T-001", "key=stay", AgentType::Claude, &["src/a.rs"]);
    world.dashboard_until(&[], || world.status("T-001") == TaskStatus::Completed);
    assert_eq!(world.status("T-001"), TaskStatus::Completed);
    assert!(!world.marks().contains("end"), "it was still at work");
}

#[test]
fn the_exit_code_says_whether_everything_is_done() {
    // codex fails its task; T-002 waits for that one.
    let world = World::new();
    world.task("T-001", "key=fail", AgentType::Codex, &[]);
    world.task("T-002", "key=a", AgentType::Claude, &[]);
    world.needs("T-002", "T-001");
    let start = &["start", "--i-accept-subscription-risk"][..];
    let code = |args: &[&str]| {
        let output = world.run(args);
        (output.status.code(), said(&output))
    };

    let (one, text) = code(&["run", "--task", "T-001", "--agent", "codex"]);
    assert_eq!(one, Some(1), "{text}");
    for args in [&["run"][..], start] {
        world.task("T-001", "key=fail", AgentType::Codex, &[]);
        let (all, text) = code(args);
        assert_eq!(all, Some(1), "{args:?}: {text}");
        assert_eq!(world.status("T-002"), TaskStatus::Pending);
    }
    assert_eq!(
        code(&["run", "--task", "T-009", "--agent", "codex"]).0,
        Some(1)
    );
    assert_eq!(code(&["run", "--dry-run"]).0, Some(0));

    // Asked only for the tasks of one agent, and those are done.
    world.task("T-002", "key=a", AgentType::Claude, &[]);
    let only = [start, &["--agent", "claude"]].concat();
    let (claude, text) = code(&only);
    assert_eq!(claude, Some(0), "{text}");
    world.task("T-001", "key=a", AgentType::Codex, &[]);
    assert_eq!(code(&["run"]).0, Some(0));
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
    let output = world.run(&["run", "--parallel", "2"]);
    let text = said(&output);
    let line = "7 of 8 open tasks name no files, so forge cannot see whether they overlap: \
                T-001, T-002, T-003, T-004, T-005 and 2 more. \
                Name them one by one with `forge task files T-001 src/a.rs`, or put a line \
                \"Files: src/a.rs\" under each heading in SPEC.md and run `forge plan --generate` again.";
    assert_eq!(text.matches(line).count(), 1, "{text}");
    let world = World::new();
    for id in ["T-001", "T-002"] {
        world.task(id, "key=x", AgentType::Claude, &[]);
    }
    let output = world.run(&["run", "--parallel", "1"]);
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
        let output = world.run(&["plan", "--generate"]);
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

/// A plan of v1.9.0 or older names no files. One command per task gives it the check.
#[test]
fn a_command_names_the_files_of_a_task_that_is_there() {
    let world = World::new();
    world.task("T-001", "key=a", AgentType::Claude, &[]);
    world.task("T-002", "key=a", AgentType::Codex, &[]);
    world.task("T-003", "key=b", AgentType::Codex, &[]);
    let forge_dir = world.project.join(".forge");
    let mut done = Task::read_from_json(&forge_dir, "T-003").unwrap();
    done.status = TaskStatus::Completed;
    done.locked_files = vec!["src/\u{1b}[2Ja.rs".into()];
    done.write_json(&forge_dir).unwrap();
    std::fs::write(forge_dir.join("tasks/T-004.json"), "{ half a task").unwrap();
    let files = |args: &[&str]| {
        let output = world.run(&[&["task", "files"], args].concat());
        (output.status.success(), said(&output))
    };
    let named = |id| Task::read_from_json(&forge_dir, id).unwrap().locked_files;

    assert!(files(&["T-001"]).1.contains("T-001 names no files"));
    // What stands in a task file can come with a stranger's project.
    let (works, said) = files(&["T-003"]);
    assert!(works && !said.contains('\u{1b}'), "{said:?}");
    // Commas separate, as in the line `Files:` of a spec.
    for args in [
        &["T-001", "src/a.rs,", "docs/", ","][..],
        &["T-002", "`src/a.rs`,docs/"],
    ] {
        let (works, said) = files(args);
        let id = args[0];
        assert!(works && said.contains("works on src/a.rs, docs/"), "{said}");
        assert_eq!(named(id), ["src/a.rs", "docs/"]);
    }
    let text = std::fs::read_to_string(forge_dir.join("tasks/T-001.md")).unwrap();
    assert!(text.contains("- `src/a.rs`"), "{text}");
    assert!(files(&["T-002"]).1.contains("works on src/a.rs, docs/"));

    for (args, why) in [
        (&["T-009", "src/a.rs"][..], "there is no task T-009"),
        (&["t-001", "src/a.rs"], "there is no task t-001"),
        (&["../T-001", "src/a.rs"], "there is no task ../T-001"),
        (&["T-003", "src/a.rs"], "is finished"),
        (
            &["T-001", "src/b.rs", "../out.rs"],
            "no file of this project",
        ),
        (&["T-001", "/etc/hosts"], "no file of this project"),
        (&["T-001", "..\\out.rs"], "no file of this project"),
        (&["T-001", "src/b.rs,../out.rs"], "no file of this project"),
        (&["T-001", ","], "no file is named"),
        (&["T-001", ""], "no file is named"),
        (&["T-004", "src/a.rs"], "T-004.json cannot be read"),
    ] {
        let (works, said) = files(args);
        assert!(!works && said.contains(why), "{args:?}: {said}");
    }
    assert_eq!(named("T-001"), ["src/a.rs", "docs/"]);

    // A task that an agent has claimed keeps what is reserved.
    world.claim("T-001");
    let (works, said) = files(&["T-001", "src/b.rs"]);
    assert!(!works && said.contains("somebody works on T-001"), "{said}");
    assert_eq!(named("T-001"), ["src/a.rs", "docs/"]);
    assert!(
        world
            .run(&["sync", "--give-back", "T-001"])
            .status
            .success()
    );

    // And the two do not run at the same time any more.
    let output = world.run(&["start", "--i-accept-subscription-risk"]);
    let marks = std::fs::read_to_string(world.root.path().join("marks")).unwrap();
    assert!(!marks.contains("OVERLAP"), "{marks}");
    assert_eq!(
        marks.matches("end").count(),
        2,
        "{marks}: {}",
        crate::said(&output)
    );
}

/// On a subscription an agent pauses between two tasks. Behind the last one there is nothing to wait for.
#[test]
fn a_run_ends_with_its_last_task_and_keeps_the_pause_between_two() {
    let world = World::new();
    world.task("T-001", "key=a", AgentType::Claude, &[]);
    world.task("T-002", "key=b", AgentType::Codex, &[]);
    world.task("T-003", "key=c", AgentType::Codex, &[]);
    world.task("T-004", "key=fail", AgentType::Codex, &[]);
    // For the second one of claude something is still at work when the first one ends.
    world.task("T-005", "key=d", AgentType::Claude, &[]);
    world.needs("T-005", "T-003");
    // This one never starts, so nobody waits for it either.
    world.task("T-006", "key=e", AgentType::Claude, &[]);
    world.needs("T-006", "T-004");
    // The other agent ends the plan, while claude pauses again.
    world.task("T-007", "key=f", AgentType::Codex, &[]);
    world.needs("T-007", "T-005");
    let auth = world.run(&["config", "claude.auth", "subscription"]);
    assert!(auth.status.success());
    let state_mgr = StateManager::new(world.project.join(".forge"));
    let mut state = state_mgr.load().unwrap();
    state.scheduler.pacing_min_secs = 12;
    state.scheduler.pacing_max_secs = 12;
    state_mgr.save(&state).unwrap();

    // Each task works for longer than the second between two looks.
    let start = || {
        let started = Instant::now();
        let output = world
            .command(&["start", "--i-accept-subscription-risk"])
            .env("WORK", "2.5")
            .output()
            .unwrap();
        (started.elapsed().as_secs(), said(&output))
    };
    let (took, text) = start();
    let marks = world.marks();
    assert!(marks.ends_with("end T-007\n"), "{marks}: {text}");
    assert_eq!(world.status("T-006"), TaskStatus::Pending);
    // 2.5 s, the pause of 12 s, and two more tasks. A second whole pause would make it 29.
    assert!((19..27).contains(&took), "{took} s: {text}");

    // One task alone: no pause, and no word of one.
    world.task("T-008", "key=g", AgentType::Claude, &[]);
    let (took, text) = start();
    assert_eq!(world.status("T-008"), TaskStatus::Completed, "{text}");
    assert!(took < 12 && !text.contains("Subscription pacing"), "{text}");
}

/// A spec with all that a terminal takes for a key: Windows line ends, a lone Enter, an escape sequence.
const HARD_SPEC: &str = "# Shop\r\n\r\n## The login key=a\r\n\r\nWith mail\rand password.\u{1b}[2J\r\n\r\n\
    ```sh\r\n## no heading\r\ncurl /login\r\n```\r\n\r\nAcceptance criteria:\r\n- five tries lock it\r\n\r\n\
    ## The cart key=b\r\nDepends on: the login key=a\r\nIt keeps the items.\r\n";

impl World {
    fn planned(agent: AgentType) -> Self {
        let world = Self::new();
        std::fs::write(world.project.join("SPEC.md"), HARD_SPEC).unwrap();
        let output = world.run(&["plan", "--generate"]);
        assert!(output.status.success(), "{}", said(&output));
        let forge_dir = world.project.join(".forge");
        for id in ["T-001", "T-002"] {
            let mut task = Task::read_from_json(&forge_dir, id).unwrap();
            task.assigned_to = Some(agent.clone());
            task.write_json(&forge_dir).unwrap();
        }
        world
    }

    fn told(&self, id: &str) -> String {
        std::fs::read_to_string(self.root.path().join(format!("told-{id}"))).unwrap_or_default()
    }
}

/// `forge run` hands over the text as it stands in the spec, and one task waits for the other.
#[test]
fn an_agent_is_told_what_the_spec_says() {
    for agent in [AgentType::Claude, AgentType::Codex] {
        let world = World::planned(agent);
        let output = world.run(&["run", "--parallel", "2"]);
        assert!(output.status.success(), "{}", said(&output));
        let told = world.told("T-001");
        for part in [
            "With mail\nand password.[2J\n\n```sh\n## no heading\ncurl /login\n```",
            "- five tries lock it",
        ] {
            assert!(told.contains(part), "{part:?}: {told}");
        }
        assert!(world.told("T-002").contains("It keeps the items."));
        let marks = world.marks();
        let at = |mark| marks.find(mark).unwrap();
        assert!(at("end T-001") < at("start T-002"), "{marks}");

        // Whoever checks the work is told the same.
        assert!(world.run(&["verify"]).status.success());
        let output = world.run(&["run"]);
        assert!(output.status.success(), "{}", said(&output));
        let check = world.told("V-001");
        assert!(check.contains("curl /login\n```"), "{check}");
        assert_eq!(check.matches("five tries lock it").count(), 1, "{check}");
    }
}

/// Typed into its terminal it is one line: nothing sends half of it.
#[test]
fn an_agent_in_a_terminal_gets_the_whole_text_in_one_line() {
    let world = World::planned(AgentType::Claude);
    let there = || world.status("T-001") == TaskStatus::Completed;
    let screen = world.dashboard_until(&["--pty"], there);
    let told = world.told("T-001");
    for part in [
        "With mail and password.[2J  ```sh ## no heading curl /login ```",
        "- five tries lock it",
        ".forge/tasks/T-001.md",
        "/signals/T-001",
    ] {
        assert!(told.contains(part), "{part:?}: {told}\n{screen}");
    }
}

/// Lists of all tasks say where the text is. The one who takes the task gets it.
#[test]
fn a_long_text_goes_only_to_the_agent_that_works_on_it() {
    let world = World::planned(AgentType::Claude);
    let list = world.mcp("forge_get_tasks", serde_json::json!({}));
    let plan = std::fs::read_to_string(world.project.join(".forge/plan.md")).unwrap();
    assert!(world.run(&["sync"]).status.success());
    let context = std::fs::read_to_string(world.project.join("CLAUDE.md")).unwrap();
    for (name, text) in [("list", list), ("plan.md", plan), ("CLAUDE.md", context)] {
        assert!(!text.contains("curl /login"), "{name}: {text}");
        assert!(text.contains(".forge/tasks/T-001.md"), "{name}: {text}");
        assert!(text.contains("Implement: The login"), "{name}: {text}");
    }
    let file = std::fs::read_to_string(world.project.join(".forge/tasks/T-001.md")).unwrap();
    assert!(file.contains("curl /login") && file.contains("- [ ] five tries lock it"));
    let claim = world.claim("T-001");
    assert!(
        claim.contains("curl /login") && claim.contains("Claim mark"),
        "{claim}"
    );
}
