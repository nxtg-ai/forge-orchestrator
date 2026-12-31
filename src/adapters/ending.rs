//! How a task ended. Claude Code, Codex and Antigravity (agy) all end with 0 after they were refused what
//! a task needed, so their exit code alone is no proof. Each says it in its output, in its own way.

use super::{ExecutionResult, process_output};
use crate::core::reserve::{Running, shown};
use crate::core::state::StateManager;
use crate::core::task::{AgentType, Task};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// Where an agent said something.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Stream {
    Stdout,
    Stderr,
}

#[derive(Debug, Clone, PartialEq)]
enum Refused {
    /// To write this file.
    File(String),
    /// To run this command, or to use this other tool.
    Command(String),
}

/// What an agent said about its own run, line by line.
#[derive(Debug)]
pub(crate) struct Heard {
    agent: AgentType,
    /// Whether the tool as a whole could write, as far as it said so.
    can_write: Option<bool>,
    refused: Vec<Refused>,
    /// The tool gave up where it was refused.
    stopped: bool,
    /// Why the tool gave up although nothing was refused: no key, no model.
    failed: Option<String>,
    /// It was asked to say when the task is done, and is back at its prompt without that.
    no_word: bool,
    wrote: Vec<String>,
    ran: Vec<String>,
    /// The tool names all it does, and there was nothing that can change a file. So a file that changed
    /// is from somebody else.
    did_nothing: bool,
    /// Claude Code: how many calls that can change a file had an answer, also a bad one.
    answers: usize,
    /// Claude Code: calls without an answer so far.
    calls: HashMap<String, Refused>,
    /// Codex: the last two lines, and how many lines `--------` there were.
    before: [String; 2],
    rules: usize,
}

const WRITING_TOOLS: [&str; 4] = ["Write", "Edit", "MultiEdit", "NotebookEdit"];
const READING_TOOLS: [&str; 5] = ["Read", "Glob", "Grep", "LS", "TodoWrite"];

impl Heard {
    pub fn new(agent: &AgentType) -> Self {
        Self {
            agent: match agent {
                AgentType::Any => AgentType::Claude,
                agent => agent.clone(),
            },
            can_write: None,
            refused: Vec::new(),
            stopped: false,
            failed: None,
            no_word: false,
            wrote: Vec::new(),
            ran: Vec::new(),
            did_nothing: false,
            answers: 0,
            calls: HashMap::new(),
            before: Default::default(),
            rules: 0,
        }
    }

    /// An agent in a terminal, which says nothing about its run but what its screen shows.
    pub fn at_its_prompt(agent: &AgentType, failed: Option<String>) -> Self {
        Self {
            failed,
            no_word: true,
            ..Self::new(agent)
        }
    }

    pub fn hear(&mut self, line: &str, from: Stream) {
        match (&self.agent, from) {
            (AgentType::Claude, Stream::Stdout) => self.hear_claude(line),
            (AgentType::Codex, Stream::Stderr) => self.hear_codex(line),
            (AgentType::Gemini, Stream::Stderr) => self.hear_agy(line),
            _ => {}
        }
    }

    /// One line of `--output-format stream-json`.
    fn hear_claude(&mut self, line: &str) {
        let Ok(said) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let call = |name: &Value, input: &Value| {
            let name = name.as_str().unwrap_or("a tool");
            let text = |key: &str| input[key].as_str().map(str::to_string);
            if WRITING_TOOLS.contains(&name) {
                let file = text("file_path").or_else(|| text("notebook_path"));
                Refused::File(file.unwrap_or_else(|| "a file".into()))
            } else {
                Refused::Command(text("command").unwrap_or_else(|| name.into()))
            }
        };
        let parts = || said["message"]["content"].as_array().into_iter().flatten();
        match said["type"].as_str().unwrap_or_default() {
            "system" if said["subtype"] == "init" => {
                self.can_write = match said["permissionMode"].as_str() {
                    Some("acceptEdits" | "bypassPermissions" | "auto") => Some(true),
                    // Single files can still be allowed in its settings.
                    _ => None,
                };
            }
            "assistant" => {
                for part in parts().filter(|part| part["type"] == "tool_use") {
                    let id = part["id"].as_str().unwrap_or_default().to_string();
                    self.calls.insert(id, call(&part["name"], &part["input"]));
                }
            }
            "user" => {
                for part in parts().filter(|part| part["type"] == "tool_result") {
                    let id = part["tool_use_id"].as_str().unwrap_or_default();
                    let call = self.calls.remove(id);
                    let reads = |name: &String| READING_TOOLS.contains(&name.as_str());
                    if !matches!(&call, Some(Refused::Command(name)) if reads(name)) {
                        self.answers += 1;
                    }
                    match call {
                        Some(_) if part["is_error"] == true => {}
                        Some(Refused::File(file)) => self.wrote.push(file),
                        Some(Refused::Command(command)) => self.ran.push(command),
                        None => {}
                    }
                }
            }
            "result" => {
                let denied = said["permission_denials"].as_array().into_iter().flatten();
                self.refused = denied
                    .map(|denied| call(&denied["tool_name"], &denied["tool_input"]))
                    .collect();
                self.did_nothing = self.answers <= self.refused.len();
            }
            _ => {}
        }
    }

    /// The head of `codex exec`, between two lines `--------`, names the sandbox. A command that the
    /// sandbox stopped is shown as `<command>`, ` exited 1 in 24ms:`, `Command denied by sandbox`.
    fn hear_codex(&mut self, line: &str) {
        if line == "--------" {
            self.rules += 1;
        } else if self.rules == 1
            && let Some(sandbox) = line.strip_prefix("sandbox: ")
        {
            self.can_write = Some(!sandbox.starts_with("read-only"));
        } else if self.rules > 1
            && line.trim() == "Command denied by sandbox"
            && self.before[1].starts_with(" exited ")
        {
            let command = &self.before[0];
            let command = command.rsplit_once(" in ").map_or(&**command, |(c, _)| c);
            self.refused.push(Refused::Command(command.into()));
        } else if self.rules > 1 && line.starts_with(" succeeded in ") {
            let command = &self.before[1];
            let command = command.rsplit_once(" in ").map_or(&**command, |(c, _)| c);
            self.ran.push(command.into());
        }
        self.before.swap(0, 1);
        self.before[1] = line.to_string();
    }

    /// `agy: no output produced — a tool required the "write_file" permission that headless mode cannot
    /// prompt for, so it was auto-denied. …`
    fn hear_agy(&mut self, line: &str) {
        if !line.starts_with("agy: ") || !line.contains("auto-denied") {
            return;
        }
        let name = line.split('"').nth(1).unwrap_or("a tool");
        self.stopped = true;
        if matches!(name, "write_file" | "edit_file") {
            self.can_write = Some(false);
            self.refused.push(Refused::File("a file".into()));
        } else {
            self.refused.push(Refused::Command(name.into()));
        }
    }
}

/// How agy 1.6.7 says in a terminal that it cannot go on; without one it ends with 3. `⚠ agent executor error: generating and executing: Error 400,
/// Message: API key not valid., Status: INVALID_ARGUMENT, Details: []`
pub(crate) const GAVE_UP: &str = "agent executor error:";

pub(crate) fn why_gave_up(text: &str) -> Option<String> {
    let (_, why) = text.split_once(GAVE_UP)?;
    let why = why.split(", Status:").next().unwrap_or(why).trim();
    let why = why
        .strip_prefix("generating and executing:")
        .unwrap_or(why)
        .trim();
    Some(short(why, Path::new("")))
}

/// Whether the task is to leave something in the project. A review and a check may not.
pub(crate) fn has_to_write(task: &Task) -> bool {
    !matches!(task.task_type.as_deref(), Some("review" | "verify" | "uat"))
}

/// Whether running something is what the task is about.
fn has_to_run(task: &Task) -> bool {
    matches!(task.task_type.as_deref(), Some("test" | "verify"))
}

/// The tool as its maker calls it, and its name in `forge config`.
fn names(agent: &AgentType) -> (&'static str, &'static str) {
    match agent {
        AgentType::Claude | AgentType::Any => ("Claude Code", "claude"),
        AgentType::Codex => ("Codex", "codex"),
        AgentType::Gemini => ("Antigravity (agy)", "gemini"),
    }
}

/// How a task ended whose agent said that all went well.
#[derive(Debug, PartialEq)]
pub(crate) enum Ending {
    /// Done, with a line for the user when the agent was refused something on the way.
    Done(Option<String>),
    /// The same for a review or a check that changed no file, so there is nothing of it to commit.
    Read(Option<String>),
    /// The tool could write and says that it is done, but no file changed. It can be right: there may have
    /// been nothing left to do.
    Empty,
    NotDone {
        why: String,
        /// The tool can write nothing in this project, so the next task that has to would end the same.
        read_only: bool,
    },
}

impl Ending {
    pub fn is_done(&self) -> bool {
        !matches!(self, Self::NotDone { .. })
    }

    /// Whether a commit in the name of the task is true.
    pub fn left_work(&self) -> bool {
        matches!(self, Self::Done(_))
    }

    /// What the user should know although the task is done.
    pub fn note(&self) -> Option<&str> {
        match self {
            Self::Done(note) | Self::Read(note) => note.as_deref(),
            _ => None,
        }
    }
}

/// One start of an agent.
#[derive(Debug, Clone)]
struct Started {
    agent: AgentType,
    permissions: String,
    at: Option<SystemTime>,
    /// Nobody else worked in the project at the same time.
    alone: bool,
}

/// The agents that one forge has started, and what it learned about their tools.
#[derive(Debug, Clone, Default)]
pub(crate) struct Together(Arc<Mutex<Agents>>);

#[derive(Debug, Default)]
struct Agents {
    running: HashMap<String, Started>,
    read_only: HashSet<AgentType>,
    /// Tasks that ended without being done for want of a permission.
    refused: HashSet<String>,
}

impl Together {
    fn agents(&self) -> std::sync::MutexGuard<'_, Agents> {
        self.0.lock().unwrap_or_else(|broken| broken.into_inner())
    }

    /// Right before an agent starts on a task.
    pub fn begin(&self, project_root: &Path, task: &Task, agent: &AgentType, permissions: &str) {
        let mut agents = self.agents();
        agents.running.remove(&task.id);
        agents.refused.remove(&task.id);
        for other in agents.running.values_mut() {
            other.alone = false;
        }
        let started = Started {
            agent: agent.clone(),
            permissions: permissions.into(),
            at: now_in(&project_root.join(".forge")),
            alone: agents.running.is_empty(),
        };
        agents.running.insert(task.id.clone(), started);
    }

    /// The agent has ended, well or not. `None` for a task that did not begin here.
    fn over(&self, task_id: &str) -> Option<Started> {
        self.agents().running.remove(task_id)
    }

    /// The agent ended badly, or the task is judged by something else.
    pub fn forget(&self, task_id: &str) {
        self.over(task_id);
    }

    /// Judge a task whose agent ended with 0.
    pub fn judge(
        &self,
        project_root: &Path,
        task: &Task,
        heard: &Heard,
        running: Option<&Running>,
    ) -> Ending {
        let Some(mut started) = self.over(&task.id) else {
            return Ending::Done(None);
        };
        // Another forge, or an agent that claimed a task through MCP.
        let others = StateManager::new(project_root.join(".forge")).load();
        started.alone &= others.is_ok_and(|state| {
            let ours = |lock| running.is_some_and(|running| running.has(lock));
            state.active_locks.values().all(ours)
        });
        let ending = started.judge(project_root, task, heard);
        if let Ending::NotDone { read_only, .. } = &ending {
            let mut agents = self.agents();
            agents.refused.insert(task.id.clone());
            if *read_only {
                agents.read_only.insert(started.agent);
            }
        }
        ending
    }

    /// Whether this tool was found read-only and still is, so that the task would end like the one before.
    pub fn would_be_refused(&self, project_root: &Path, task: &Task, agent: &AgentType) -> bool {
        has_to_write(task)
            && self.agents().read_only.contains(agent)
            && !crate::consent::agent_settings(project_root, &agent.to_string())
                .is_ok_and(|(_, permissions)| permissions == "yolo")
    }

    /// Whether the task ended for want of a permission. Another try costs the same and ends the same.
    pub fn was_refused(&self, task_id: &str) -> bool {
        self.agents().refused.contains(task_id)
    }

    /// The user wants another try.
    pub fn try_again(&self, agent: &AgentType) {
        self.agents().read_only.remove(agent);
    }
}

impl Started {
    /// The one command that helps.
    fn way_out(&self, to: &str) -> String {
        let (_, key) = names(&self.agent);
        if self.permissions == "yolo" {
            return "forge allowed it, so look at the tool's own settings.".into();
        }
        format!(
            "forge starts it read-only. Let it {to}, in a project you trust: forge config \
             {key}.permissions yolo"
        )
    }

    fn judge(&self, project_root: &Path, task: &Task, heard: &Heard) -> Ending {
        let wrote_here = heard.wrote.iter().any(|file| is_inside(project_root, file));
        match self.judge_what_it_said(project_root, task, heard) {
            Ending::Done(note)
                if !has_to_write(task)
                    && !self.left_something(project_root, task, heard, wrote_here) =>
            {
                Ending::Read(note)
            }
            ending => ending,
        }
    }

    fn judge_what_it_said(&self, project_root: &Path, task: &Task, heard: &Heard) -> Ending {
        let (tool, _) = names(&self.agent);
        let not_done = |why: String, read_only: bool| Ending::NotDone {
            why: format!("{why}. {}", self.way_out("write")),
            read_only,
        };
        let not_run = |why: String| Ending::NotDone {
            why: format!("{why}. {}", self.way_out("run commands")),
            read_only: false,
        };
        if let Some(error) = &heard.failed {
            let key = super::gemini::key_not_used(project_root, &self.agent);
            return Ending::NotDone {
                why: format!(
                    "{tool} gave up: {error}{}{}",
                    if error.ends_with('.') { "" } else { "." },
                    key.map(|key| format!(" {key}")).unwrap_or_default()
                ),
                read_only: false,
            };
        }
        let inside = |file: &str| is_inside(project_root, file);
        // With a shell command, say. Beside others that is no proof, unless the file was reserved.
        let came = |file: &str| {
            let sure = !heard.did_nothing
                && (self.alone || task.locked_files.iter().any(|mine| mine == file));
            let there = project_root.join(file);
            sure && there.is_file() && self.at.is_some_and(|at| changed_since(&there, at))
        };
        // What it was refused and could not do later either.
        let file = heard.refused.iter().find_map(|refused| match refused {
            Refused::File(file) if !heard.wrote.contains(file) && !came(file) => Some(file),
            _ => None,
        });
        let command = heard.refused.iter().find_map(|refused| match refused {
            Refused::Command(command) if !ran_later(command, &heard.ran) => Some(command),
            _ => None,
        });
        let wrote_here = heard.wrote.iter().any(|file| inside(file));

        if let Some(file) = file {
            let here = file == "a file" || inside(file);
            let why = format!("{tool} was refused to write {}", short(file, project_root));
            // A review may try to leave a note. Its answer is there all the same, unless the tool gave up.
            let left = || self.left_something(project_root, task, heard, wrote_here);
            if heard.stopped || (has_to_write(task) && (here || !left())) {
                return not_done(why, here && !wrote_here);
            }
            return Ending::Done(Some(why));
        }
        if has_to_write(task) && heard.can_write == Some(false) {
            return not_done(format!("{tool} ran read-only, so it wrote no file"), true);
        }
        if let Some(command) = command {
            let why = format!("{tool} was refused to run {}", short(command, project_root));
            if heard.stopped {
                return not_run(format!("{why}, and stopped there"));
            }
            if has_to_run(task) {
                return not_run(why);
            }
            if !has_to_write(task) || self.permissions == "yolo" || heard.can_write == Some(true) {
                return Ending::Done(Some(why));
            }
            return match self.left_something(project_root, task, heard, wrote_here) {
                true => Ending::Done(Some(why)),
                false => not_run(format!("{why}, and forge sees no file from this task")),
            };
        }
        if has_to_write(task)
            && self.permissions != "yolo"
            && heard.can_write != Some(true)
            && !self.left_something(project_root, task, heard, wrote_here)
        {
            let others = match self.alone {
                true => "",
                false => " that is surely from this task, because others worked at the same time",
            };
            return not_done(format!("{tool} ended, no file changed{others}"), false);
        }
        if has_to_write(task)
            && self.alone
            && !self.left_something(project_root, task, heard, wrote_here)
        {
            if heard.no_word {
                return Ending::NotDone {
                    why: format!(
                        "{tool} is back at its prompt without a word that the task is done, and no file \
                         changed. Its pane shows what it said."
                    ),
                    read_only: false,
                };
            }
            return Ending::Empty;
        }
        Ending::Done(None)
    }

    /// Whether the task left something in the project. A file that somebody else can have written
    /// at the same time is no proof, unless it was reserved for this task.
    fn left_something(&self, root: &Path, task: &Task, heard: &Heard, wrote_here: bool) -> bool {
        if wrote_here {
            return true;
        }
        if heard.did_nothing {
            return false;
        }
        let Some(at) = self.at else {
            return false;
        };
        match self.alone {
            true => changed_since(root, at),
            // The names come from the project, which can be a stranger's: never look outside it.
            false => task
                .locked_files
                .iter()
                .filter(|file| crate::core::file_name::stays_below(file).is_ok())
                .any(|file| changed_since(&root.join(file), at)),
        }
    }
}

/// Whether what was refused in this command ran after all, for example without the `cd` before it.
fn ran_later(command: &str, ran: &[String]) -> bool {
    let programs = |command: &str| -> HashSet<String> {
        command
            .split(['&', ';', '|', '\n'])
            .filter_map(|part| part.split_whitespace().next())
            .filter(|program| *program != "cd")
            .map(str::to_string)
            .collect()
    };
    let ran: HashSet<String> = ran.iter().flat_map(|command| programs(command)).collect();
    let refused = programs(command);
    !refused.is_empty() && refused.is_subset(&ran)
}

fn is_inside(root: &Path, file: &str) -> bool {
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let file = root.join(file);
    let climbs = file
        .components()
        .any(|c| c == std::path::Component::ParentDir);
    // The file may not be there: go by the first folder above it that is.
    let there = file.ancestors().find(|path| path.exists());
    !climbs && there.is_some_and(|there| real(there).starts_with(real(root)))
}

/// A file or a command for one line on the screen.
fn short(text: &str, root: &Path) -> String {
    let below = Path::new(text).strip_prefix(root).ok();
    let text = below.and_then(Path::to_str).unwrap_or(text);
    let text = text.lines().next().unwrap_or_default();
    match text.char_indices().nth(80) {
        Some((end, _)) => shown(&format!("{}…", &text[..end])),
        None => shown(text),
    }
}

/// The time as the disk of this folder keeps it: its clock can be coarser than that of the program.
fn now_in(folder: &Path) -> Option<SystemTime> {
    let file = folder.join(format!("time-{}", uuid::Uuid::new_v4()));
    std::fs::write(&file, "").ok()?;
    let at = std::fs::metadata(&file).and_then(|file| file.modified());
    std::fs::remove_file(&file).ok();
    at.ok()
}

/// Whether a file at or below `place` is new or was changed since then. Files that git ignores count, but
/// not the one that forge itself writes to, as in `forge run > log.txt`.
fn changed_since(place: &Path, at: SystemTime) -> bool {
    let ours = own_output();
    walkdir::WalkDir::new(place)
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() == 0 || !matches!(entry.file_name().to_str(), Some(".git" | ".forge"))
        })
        .flatten()
        .filter(|entry| !entry.file_type().is_dir())
        .filter_map(|entry| entry.metadata().ok())
        .filter(|file| !ours.contains(&number(file)))
        .any(|file| last_change(&file).is_some_and(|change| change >= at))
}

/// The files behind the output of this forge, each by its number on the disk.
#[cfg(unix)]
fn own_output() -> Vec<(u64, u64)> {
    use std::os::fd::AsFd;
    let (out, err) = (std::io::stdout(), std::io::stderr());
    [
        out.as_fd().try_clone_to_owned(),
        err.as_fd().try_clone_to_owned(),
    ]
    .into_iter()
    .flatten()
    .filter_map(|fd| std::fs::File::from(fd).metadata().ok())
    .map(|file| number(&file))
    .collect()
}

#[cfg(unix)]
fn number(file: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (file.dev(), file.ino())
}

#[cfg(not(unix))]
fn own_output() -> Vec<(u64, u64)> {
    Vec::new()
}

#[cfg(not(unix))]
fn number(_: &std::fs::Metadata) -> (u64, u64) {
    (0, 0)
}

/// Also right for a file that was moved here, or that came out of an archive with its old date.
fn last_change(file: &std::fs::Metadata) -> Option<SystemTime> {
    let modified = file.modified().ok();
    #[cfg(unix)]
    let other = {
        use std::os::unix::fs::MetadataExt;
        let nanos = u32::try_from(file.ctime_nsec()).unwrap_or_default();
        let since =
            std::time::Duration::new(u64::try_from(file.ctime()).unwrap_or_default(), nanos);
        Some(SystemTime::UNIX_EPOCH + since)
    };
    #[cfg(not(unix))]
    let other = file.created().ok();
    modified.max(other)
}

/// Before the first start: which tools forge starts read-only although a task there has to write, or to run
/// something. One line for each. Their own settings may still allow it, so it is no reason to stop.
pub(crate) fn read_only_ahead<'a>(
    project_root: &Path,
    tasks: impl IntoIterator<Item = (&'a Task, AgentType)>,
) -> Vec<String> {
    let mut found: Vec<(AgentType, Vec<String>)> = Vec::new();
    for (task, agent) in tasks {
        if !has_to_write(task) && !has_to_run(task) {
            continue;
        }
        match found.iter_mut().find(|(other, _)| *other == agent) {
            Some((_, ids)) => ids.push(shown(&task.id)),
            None => found.push((agent, vec![shown(&task.id)])),
        }
    }
    found.retain(|(agent, _)| {
        crate::consent::agent_settings(project_root, &agent.to_string())
            .is_ok_and(|(_, permissions)| permissions != "yolo")
    });
    let line = |(agent, ids): (AgentType, Vec<String>)| {
        let (tool, key) = names(&agent);
        let more = match ids.len().saturating_sub(3) {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        let has = if ids.len() == 1 { "has" } else { "have" };
        format!(
            "{tool} starts read-only, but {}{more} {has} to write files or run something. Unless the \
             tool's own settings allow it, that is not done at the end. Let it write, in a project you \
             trust: forge config {key}.permissions yolo",
            ids[..ids.len().min(3)].join(", ")
        )
    };
    found.into_iter().map(line).collect()
}

/// Run an agent without a terminal, and listen to what it says about itself.
pub(crate) async fn run(
    cmd: Command,
    agent: &AgentType,
) -> anyhow::Result<(ExecutionResult, Heard)> {
    let mut cmd = tokio::process::Command::from(cmd);
    // It does not outlive a forge that gives up.
    let output = cmd.kill_on_drop(true).output().await?;
    let mut heard = Heard::new(agent);
    for (text, from) in [
        (&output.stdout, Stream::Stdout),
        (&output.stderr, Stream::Stderr),
    ] {
        for line in String::from_utf8_lossy(text).lines() {
            heard.hear(line, from);
        }
    }
    Ok((process_output(output), heard))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::task::TaskManager;

    // What the programs said: Claude Code 2.1.358, codex-cli 0.180.0, agy 1.6.7. The real ones run in
    // tests/refused/check.sh.
    const REFUSED_WRITE: &str = r#"{"type":"system","subtype":"init","permissionMode":"default"}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_0","name":"Write","input":{"file_path":"hello.txt","content":"hi\n"}}]}}
{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"Claude requested permissions to write to hello.txt, but you haven't granted it yet.","is_error":true,"tool_use_id":"toolu_0"}]}}
{"type":"result","subtype":"success","is_error":false,"result":"done","permission_denials":[{"tool_name":"Write","tool_use_id":"toolu_0","tool_input":{"file_path":"hello.txt","content":"hi\n"}}]}"#;
    const WROTE_BUT_NO_TESTS: &str = r#"{"type":"system","subtype":"init","permissionMode":"acceptEdits"}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_0","name":"Write","input":{"file_path":"hello.txt","content":"hi\n"}}]}}
{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_0","type":"tool_result","content":"File created successfully at: hello.txt"}]}}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"cd app && pytest -q","description":"x"}}]}}
{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"This command requires approval","is_error":true,"tool_use_id":"toolu_1"}]}}
{"type":"result","subtype":"success","is_error":false,"result":"done","permission_denials":[{"tool_name":"Bash","tool_use_id":"toolu_1","tool_input":{"command":"cd app && pytest -q","description":"x"}}]}"#;
    const CODEX: &str = "OpenAI Codex v0.180.0\n--------\nworkdir: /w/x\napproval: on-request\nsandbox: read-only\nreasoning effort: none\n--------\nuser\ncreate hello.txt\nexec\n/bin/bash -lc 'echo hi > hello.txt' in /w/x\n exited 1 in 24ms:\nCommand denied by sandbox\ncodex\ndone";
    const AGY: &str = "agy: no output produced — a tool required the \"write_file\" permission that headless mode cannot prompt for, so it was auto-denied. Add an allow-rule under permissions.allow in settings.json (e.g. write_file(<target>)). Alternatively, re-run with --dangerously-skip-permissions to auto-approve all tools.";

    fn heard(agent: AgentType, from: Stream, text: &str) -> Heard {
        let mut heard = Heard::new(&agent);
        text.lines().for_each(|line| heard.hear(line, from));
        heard
    }

    fn claude(text: &str) -> Heard {
        heard(AgentType::Claude, Stream::Stdout, text)
    }

    /// The same, where it also ran a command, whose files it does not name.
    fn with_a_command(text: &str) -> Heard {
        let (before, end) = text.rsplit_once('\n').unwrap();
        claude(&format!(
            "{before}\n{}\n{}\n{end}",
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"c","name":"Bash","input":{"command":"make"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"c","content":""}]}}"#
        ))
    }

    /// Silent: the program ended well and said nothing about itself.
    fn silent(agent: AgentType) -> Heard {
        Heard::new(&agent)
    }

    fn task(id: &str, kind: &str) -> Task {
        let mut task = Task::new(id, "Hello page", "Please.");
        task.task_type = Some(kind.into());
        task
    }

    struct Project(tempfile::TempDir, Together);

    impl Project {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(dir.path().join(".forge")).unwrap();
            StateManager::new(dir.path().join(".forge"))
                .save(&Default::default())
                .unwrap();
            std::fs::write(dir.path().join("old.txt"), "from before").unwrap();
            // The clock of a disk goes in steps.
            std::thread::sleep(std::time::Duration::from_millis(30));
            Self(dir, Together::default())
        }

        fn begin(&self, task: &Task, agent: &AgentType, permissions: &str) {
            self.1.begin(self.0.path(), task, agent, permissions);
        }

        fn write(&self, file: &str) {
            let file = self.0.path().join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "new").unwrap();
        }

        fn judge(&self, task: &Task, heard: &Heard) -> Ending {
            self.1.judge(self.0.path(), task, heard, None)
        }

        /// One task by itself, from its start to its end.
        fn one(&self, kind: &str, permissions: &str, heard: &Heard) -> Ending {
            let task = task("T-001", kind);
            self.begin(&task, &heard.agent, permissions);
            self.judge(&task, heard)
        }
    }

    fn why(ending: Ending) -> (String, bool) {
        match ending {
            Ending::NotDone { why, read_only } => (why, read_only),
            done => panic!("{done:?}"),
        }
    }

    #[test]
    fn a_refused_file_is_never_a_finished_task() {
        let project = Project::new();
        for (heard, said, key) in [
            (
                claude(REFUSED_WRITE),
                "Claude Code was refused to write hello.txt",
                "claude",
            ),
            (
                heard(AgentType::Codex, Stream::Stderr, CODEX),
                "Codex ran read-only",
                "codex",
            ),
            (
                heard(AgentType::Gemini, Stream::Stderr, AGY),
                "Antigravity (agy) was refused to write a file",
                "gemini",
            ),
        ] {
            for kind in ["implement", "test", "document", "design", "fix"] {
                let (why, read_only) = why(project.one(kind, "safe", &heard));
                assert!(why.starts_with(said), "{why}");
                assert!(
                    why.ends_with(&format!("forge config {key}.permissions yolo")),
                    "{why}"
                );
                assert!(read_only);
            }
        }
    }

    #[test]
    fn a_tool_that_does_not_even_try_has_not_done_it_either() {
        let project = Project::new();
        for agent in [AgentType::Claude, AgentType::Gemini] {
            let (why, read_only) = why(project.one("implement", "safe", &silent(agent)));
            assert!(why.contains("ended, no file changed."), "{why}");
            assert!(!read_only, "it did not say so");
        }
        // A review leaves nothing, and with full permissions the word of the tool counts.
        let ending = project.one("review", "safe", &claude(REFUSED_WRITE));
        assert!(matches!(ending, Ending::Read(Some(_))), "{ending:?}");
        assert!(ending.note().unwrap().contains("was refused to write"));
        for (kind, permissions, wanted) in [
            ("review", "safe", Ending::Read(None)),
            ("review", "yolo", Ending::Read(None)),
            ("verify", "yolo", Ending::Read(None)),
            ("implement", "yolo", Ending::Empty),
        ] {
            let ending = project.one(kind, permissions, &silent(AgentType::Claude));
            assert_eq!(ending, wanted);
        }
        // A review that wrote all the same has something to commit.
        let wrote = claude(&WROTE_BUT_NO_TESTS.replace(r#""permission_denials":[{"#, r#""x":[{"#));
        assert_eq!(project.one("review", "yolo", &wrote), Ending::Done(None));
        let review = task("T-001", "review");
        project.begin(&review, &AgentType::Codex, "yolo");
        project.write("report.md");
        let ending = project.judge(&review, &silent(AgentType::Codex));
        assert_eq!(ending, Ending::Done(None));
        std::thread::sleep(std::time::Duration::from_millis(30));
        // One in a terminal was asked to say when it is done.
        for (failed, said) in [
            (
                None,
                "is back at its prompt without a word that the task is done",
            ),
            (Some("Error 500.".to_string()), "gave up: Error 500."),
        ] {
            let seen = Heard::at_its_prompt(&AgentType::Gemini, failed);
            let (why, read_only) = why(project.one("implement", "yolo", &seen));
            assert!(why.contains(said) && !read_only, "{why}");
        }
        let seen = Heard::at_its_prompt(&AgentType::Gemini, None);
        assert_eq!(project.one("review", "yolo", &seen), Ending::Read(None));
        // Beside others forge cannot know, so it says nothing.
        let (mine, other) = (task("T-001", "implement"), task("T-002", "implement"));
        project.begin(&mine, &AgentType::Codex, "yolo");
        project.begin(&other, &AgentType::Codex, "yolo");
        for task in [&mine, &other] {
            let ending = project.judge(task, &silent(AgentType::Codex));
            assert_eq!(ending, Ending::Done(None));
        }
    }

    #[test]
    fn a_tool_whose_own_settings_allow_it_goes_on_as_before() {
        let project = Project::new();
        let task = task("T-001", "implement");
        let trusted = CODEX.replace("sandbox: read-only", "sandbox: workspace-write [workdir]");
        let trusted = trusted.replace("Command denied by sandbox", "hello");
        for (heard, file) in [
            (
                claude(&WROTE_BUT_NO_TESTS.replace(r#""permission_denials":[{"#, r#""x":[{"#)),
                None,
            ),
            (
                heard(AgentType::Codex, Stream::Stderr, &trusted),
                Some("c.txt"),
            ),
            // Nothing but the file itself speaks for these.
            (silent(AgentType::Gemini), Some("a.txt")),
            (silent(AgentType::Claude), Some("target/ignored/b.txt")),
        ] {
            project.begin(&task, &heard.agent, "safe");
            file.iter().for_each(|file| project.write(file));
            assert_eq!(project.judge(&task, &heard), Ending::Done(None));
        }
    }

    /// Claude Code names all it does. What an editor or a build writes meanwhile is not from there.
    #[test]
    fn a_change_beside_a_claude_that_did_nothing_is_not_its_own() {
        let project = Project::new();
        let result = |calls: &str| {
            claude(&format!(
                "{calls}\n{}",
                r#"{"type":"result","permission_denials":[]}"#
            ))
        };
        let read = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t","name":"Read","input":{"file_path":"a"}}]}}
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t","content":"a"}]}}"#;
        let shell = read.replace("Read", "Bash");
        let failed = shell.replace(r#""content":"a""#, r#""is_error":true"#);
        for (calls, permissions, wanted) in [
            ("", "yolo", Ending::Empty),
            (read, "yolo", Ending::Empty),
            (shell.as_str(), "yolo", Ending::Done(None)),
            // A command that failed can have written before.
            (failed.as_str(), "yolo", Ending::Done(None)),
            (shell.as_str(), "safe", Ending::Done(None)),
        ] {
            let task = task("T-001", "implement");
            project.begin(&task, &AgentType::Claude, permissions);
            project.write("from-an-editor.txt");
            assert_eq!(project.judge(&task, &result(calls)), wanted, "{calls}");
        }
        why(project.one("implement", "safe", &result(read)));
    }

    #[test]
    fn a_file_counts_that_came_with_its_old_date() {
        let project = Project::new();
        let task = task("T-001", "implement");
        let outside = tempfile::tempdir().unwrap();
        let old = outside.path().join("old");
        std::fs::write(&old, "").unwrap();
        let day = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        let file = std::fs::File::options().write(true).open(&old).unwrap();
        file.set_modified(day).unwrap();
        drop(file);
        project.begin(&task, &AgentType::Gemini, "safe");
        std::fs::copy(&old, project.0.path().join("new")).unwrap();
        let file = std::fs::File::options()
            .write(true)
            .open(project.0.path().join("new"));
        file.unwrap().set_modified(day).unwrap();
        assert_eq!(
            project.judge(&task, &silent(AgentType::Gemini)),
            Ending::Done(None)
        );
    }

    #[test]
    fn a_file_of_a_neighbour_is_no_proof() {
        let project = Project::new();
        let (mine, mut other) = (task("T-001", "implement"), task("T-002", "implement"));
        other.locked_files = vec!["other.txt".into()];
        // Each order: the neighbour was there first, or came later.
        for first in [&mine, &other] {
            let second = if first.id == mine.id { &other } else { &mine };
            project.begin(first, &AgentType::Gemini, "safe");
            project.begin(second, &AgentType::Gemini, "safe");
            project.write("other.txt");
            // Reserved for the other one, so it is from there.
            assert_eq!(
                project.judge(&other, &silent(AgentType::Gemini)),
                Ending::Done(None)
            );
            let (why, read_only) = why(project.judge(&mine, &silent(AgentType::Gemini)));
            assert!(why.contains("surely from this task"), "{why}");
            assert!(!read_only);
        }
        // A name that leads out of the project proves nothing.
        let elsewhere = tempfile::tempdir().unwrap();
        let mut far = mine.clone();
        far.locked_files = vec![elsewhere.path().display().to_string()];
        project.begin(&other, &AgentType::Gemini, "safe");
        project.begin(&far, &AgentType::Gemini, "safe");
        std::fs::write(elsewhere.path().join("new"), "").unwrap();
        why(project.judge(&far, &silent(AgentType::Gemini)));
        project.1.forget("T-002");
        // Another forge, or an agent that claimed a task through MCP, is a neighbour too.
        let forge_dir = project.0.path().join(".forge");
        TaskManager::new(&forge_dir).create_task(&other).unwrap();
        StateManager::new(&forge_dir)
            .reserve("T-002", &AgentType::Codex, None, false)
            .unwrap();
        project.begin(&mine, &AgentType::Gemini, "safe");
        project.write("somewhere.txt");
        why(project.judge(&mine, &silent(AgentType::Gemini)));
    }

    #[test]
    fn a_refused_command_counts_where_running_something_is_the_task() {
        let project = Project::new();
        let said = claude(WROTE_BUT_NO_TESTS);
        let Ending::Done(Some(note)) = project.one("implement", "safe", &said) else {
            panic!("the file is there");
        };
        assert_eq!(note, "Claude Code was refused to run cd app && pytest -q");
        for kind in ["test", "verify"] {
            let (why, read_only) = why(project.one(kind, "safe", &said));
            assert!(why.contains("Let it run commands"), "{why}");
            assert!(!read_only, "the tool can write");
        }
        // It found another way to run the same.
        let mut later = claude(WROTE_BUT_NO_TESTS);
        later.ran = vec!["ls".into(), "pytest -q app".into()];
        assert_eq!(project.one("test", "safe", &later), Ending::Done(None));
        // agy ends at the first refusal, so what came after it is missing.
        let agy = AGY.replace("write_file", "command");
        let agy = heard(AgentType::Gemini, Stream::Stderr, &agy);
        assert!(
            why(project.one("review", "safe", &agy))
                .0
                .contains("stopped there")
        );
    }

    #[test]
    fn one_file_outside_the_project_says_nothing_about_the_tool() {
        let project = Project::new();
        let outside = REFUSED_WRITE.replace("hello.txt", "/elsewhere/hello.txt");
        assert!(!why(project.one("implement", "safe", &claude(&outside))).1);
        // It wrote its own file with a command, which says nothing about files.
        let task = task("T-001", "implement");
        project.begin(&task, &AgentType::Claude, "safe");
        project.write("made-by-a-command.txt");
        let ending = project.judge(&task, &with_a_command(&outside));
        assert!(matches!(ending, Ending::Done(Some(_))), "{ending:?}");
        let up = REFUSED_WRITE.replace("hello.txt", "../hello.txt");
        assert!(!why(project.one("implement", "safe", &claude(&up))).1);
        // It wrote its file, and one more elsewhere was refused.
        let both = WROTE_BUT_NO_TESTS.replace(
            r#"{"tool_name":"Bash","tool_use_id":"toolu_1","tool_input":{"command":"cd app && pytest -q""#,
            r#"{"tool_name":"Write","tool_use_id":"toolu_1","tool_input":{"file_path":"/elsewhere/x""#,
        );
        let ending = project.one("implement", "safe", &claude(&both));
        assert!(matches!(ending, Ending::Done(Some(_))), "{ending:?}");
    }

    #[test]
    fn only_the_head_of_codex_says_what_its_sandbox_is() {
        // Its answer, or a file it shows, can hold the same words.
        let fake = format!("{CODEX}\n--------\nsandbox: workspace-write\n--------");
        let said = heard(AgentType::Codex, Stream::Stderr, &fake);
        assert_eq!(said.can_write, Some(false));
        let said = heard(AgentType::Codex, Stream::Stdout, CODEX);
        assert_eq!(said.can_write, None, "its answer goes to stdout");
        let quoted = "user\nCommand denied by sandbox\n";
        let said = heard(
            AgentType::Codex,
            Stream::Stderr,
            &format!("--------\n--------\n{quoted}"),
        );
        assert!(said.refused.is_empty());
    }

    #[test]
    fn a_file_refused_once_and_written_later_is_there() {
        let project = Project::new();
        let mut said = claude(REFUSED_WRITE);
        said.wrote = vec!["hello.txt".into()];
        assert_eq!(project.one("implement", "safe", &said), Ending::Done(None));
        // Or with a command, which says nothing about files. Without one it is from somebody else.
        let task = task("T-001", "implement");
        for (said, done) in [
            (with_a_command(REFUSED_WRITE), true),
            (claude(REFUSED_WRITE), false),
        ] {
            project.begin(&task, &AgentType::Claude, "safe");
            project.write("hello.txt");
            let ending = project.judge(&task, &said);
            match done {
                true => assert_eq!(ending, Ending::Done(None)),
                false => assert!(why(ending).0.contains("refused to write hello.txt")),
            }
        }
    }

    #[test]
    fn a_name_that_a_model_made_cannot_steer_the_terminal() {
        let project = Project::new();
        for more in [0, 300] {
            let name = format!("a\\u001b[2Jb{}", "x".repeat(more));
            let said = claude(&REFUSED_WRITE.replace("hello.txt", &name));
            let (why, _) = why(project.one("implement", "safe", &said));
            assert!(!why.contains('\u{1b}') && why.len() < 300, "{why}");
        }
    }
}
