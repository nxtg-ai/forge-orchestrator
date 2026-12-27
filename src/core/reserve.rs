//! Who works on which files: one step that checks and reserves, for every way to start a task.
//!
//! `state.json` holds the reservations (`active_locks`). They change only under a system lock on
//! `.forge/running/state.lock`, so two processes never both read "free". A forge that runs tasks
//! holds a lock on a file of its own there, [`Running`]. The system drops it when the process ends,
//! also after a crash, and what that forge had reserved is free again.

use super::state::{FileLock, ForgeState, StateManager};
use super::task::{AgentType, Task, TaskManager, TaskStatus};
use chrono::Utc;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

/// What came of an attempt to start a task.
#[derive(Debug)]
pub enum Reserved {
    /// The task is yours: its files are reserved and it is marked as started.
    Yes(Box<Task>),
    /// Other tasks hold one of its files.
    Held(Vec<FileLock>),
    /// Somebody else started or finished it, or it is not there to start.
    NotPending(TaskStatus),
}

/// This process as one that runs tasks. What it reserved is free when it is gone.
#[derive(Debug)]
pub struct Running {
    name: String,
    path: PathBuf,
    /// Holds the system lock for as long as it is open.
    _file: File,
}

impl Drop for Running {
    fn drop(&mut self) {
        std::fs::remove_file(&self.path).ok();
    }
}

/// The system lock around one change of `state.json`; dropping it ends it.
pub(super) struct Exclusive {
    _file: Option<File>,
}

fn folder(forge_dir: &Path) -> anyhow::Result<PathBuf> {
    let dir = forge_dir.join("running");
    if !dir.exists() {
        std::fs::create_dir_all(&dir)?;
        // Forge commits a finished task with `git add -A`; these files are never part of it.
        std::fs::write(dir.join(".gitignore"), "*\n")?;
    }
    Ok(dir)
}

fn open(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
}

/// Whether the system lock this process has on a file keeps a second one out. Some network folders say yes to both.
fn keeps_out(path: &Path) -> bool {
    open(path).is_ok_and(|second| matches!(second.try_lock(), Err(TryLockError::WouldBlock)))
}

/// Say once that system locks do not work here, instead of acting as if they did.
fn say_no_system_locks(why: &str) {
    static SAID: OnceLock<()> = OnceLock::new();
    SAID.get_or_init(|| {
        eprintln!(
            "forge: this folder has no system file locks ({why}). Tasks of this one forge are \
             still kept apart. Do not start a second forge or an MCP client in this project."
        );
    });
}

pub(super) fn exclusive(forge_dir: &Path) -> anyhow::Result<Exclusive> {
    let path = folder(forge_dir)?.join("state.lock");
    let file = open(&path)?;
    match file.lock() {
        Ok(()) => {
            if !keeps_out(&path) {
                say_no_system_locks("a second lock was given too");
            }
            Ok(Exclusive { _file: Some(file) })
        }
        Err(e) => {
            say_no_system_locks(&e.to_string());
            Ok(Exclusive { _file: None })
        }
    }
}

impl Running {
    pub fn start(forge_dir: &Path) -> anyhow::Result<Self> {
        let _exclusive = exclusive(forge_dir)?;
        let dir = folder(forge_dir)?;
        // Files of processes that ended without cleaning up.
        for entry in std::fs::read_dir(&dir)?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("forge-") && !is_running(forge_dir, &name) {
                std::fs::remove_file(entry.path()).ok();
            }
        }
        let name = format!("forge-{}", uuid::Uuid::new_v4());
        let path = dir.join(&name);
        let file = open(&path)?;
        if let Err(e) = file.try_lock() {
            say_no_system_locks(&e.to_string());
        }
        Ok(Self {
            name,
            path,
            _file: file,
        })
    }
}

/// Whether the forge with this name still runs.
fn is_running(forge_dir: &Path, name: &str) -> bool {
    // The name comes from state.json, which can be a stranger's.
    let plain = name.starts_with("forge-") && !name.contains(['/', '\\', '.', ':']);
    plain
        && File::open(forge_dir.join("running").join(name)).is_ok_and(|file| {
            match file.try_lock() {
                Ok(()) => false,
                Err(TryLockError::WouldBlock) => true,
                // No system locks here. Better wait for a forge that is gone than disturb one that is not.
                Err(TryLockError::Error(_)) => true,
            }
        })
}

/// Whether a reservation still counts. That of a forge ends with the process; a claim through MCP has
/// no process behind it and lasts until the task is finished or given back.
fn is_live(forge_dir: &Path, lock: &FileLock, status: Option<&TaskStatus>) -> bool {
    match (&lock.holder, status) {
        (_, None | Some(TaskStatus::Completed | TaskStatus::Failed)) => false,
        // Pending too: a task that is tried again keeps its files until then.
        (Some(holder), _) => is_running(forge_dir, holder),
        // An older forge writes no holder. As before, its task does not outlive the next start.
        (None, Some(status)) => *status == TaskStatus::Assigned,
    }
}

impl StateManager {
    fn drop_dead(&self, state: &mut ForgeState, tasks: &TaskManager) {
        let forge_dir = &self.forge_dir;
        state.active_locks.retain(|id, lock| {
            let status = tasks.get_task(id).ok().map(|t| t.status);
            is_live(forge_dir, lock, status.as_ref())
        });
    }

    /// Start a task: when it is pending and none of its files is held, reserve them and mark it with
    /// `status`, in one step. `running` is this forge; a claim through MCP has none.
    ///
    /// `again` also takes a task that is finished or failed: the user named it.
    pub fn reserve(
        &self,
        task_id: &str,
        agent: &AgentType,
        running: Option<&Running>,
        again: bool,
    ) -> anyhow::Result<Reserved> {
        let _exclusive = exclusive(&self.forge_dir)?;
        let tasks = TaskManager::new(&self.forge_dir);
        let mut task = tasks.get_task(task_id)?;
        let mut state = self.load()?;
        self.drop_dead(&mut state, &tasks);

        let own = state.active_locks.get(task_id);
        if task.status != TaskStatus::Pending && (own.is_some() || !again) {
            return Ok(Reserved::NotPending(task.status));
        }
        // Pending with a reservation: the forge that has it is about to try it again.
        if let Some(lock) = own
            && lock.holder.as_deref() != running.map(|r| r.name.as_str())
        {
            return Ok(Reserved::Held(vec![lock.clone()]));
        }

        let root = match self.forge_dir.parent() {
            Some(root) if !root.as_os_str().is_empty() => root,
            _ => Path::new("."),
        };
        let mut held: Vec<FileLock> = state
            .active_locks
            .values()
            .filter(|lock| {
                lock.task_id != task_id && overlap(root, &lock.files, &task.locked_files)
            })
            .cloned()
            .collect();
        if !held.is_empty() {
            held.sort_by(|a, b| a.task_id.cmp(&b.task_id));
            return Ok(Reserved::Held(held));
        }

        state.active_locks.insert(
            task_id.to_string(),
            FileLock {
                task_id: task_id.to_string(),
                agent: agent.clone(),
                locked_at: Utc::now(),
                files: task.locked_files.clone(),
                holder: running.map(|r| r.name.clone()),
            },
        );
        state.updated_at = Utc::now();
        self.write(&state)?;

        task.status = match running {
            Some(_) => TaskStatus::InProgress,
            None => TaskStatus::Assigned,
        };
        task.assigned_to = Some(agent.clone());
        task.updated_at = Utc::now();
        if let Err(e) = tasks.update_task(&task) {
            state.active_locks.remove(task_id);
            self.write(&state)?;
            return Err(e);
        }
        Ok(Reserved::Yes(Box::new(task)))
    }

    /// Tasks that a forge left behind when it ended go back to pending, and their files are free.
    /// Tasks of a forge that still runs, and claims through MCP, stay. Returns the ids.
    pub fn free_left_behind(&self) -> anyhow::Result<Vec<String>> {
        let _exclusive = exclusive(&self.forge_dir)?;
        let tasks = TaskManager::new(&self.forge_dir);
        let mut state = self.load()?;
        let before = state.active_locks.len();
        self.drop_dead(&mut state, &tasks);
        let mut freed = Vec::new();
        for mut task in tasks.list_tasks()? {
            // A claim through MCP before v1.9 left no entry when the task named no files.
            if task.status == TaskStatus::InProgress && !state.active_locks.contains_key(&task.id) {
                task.status = TaskStatus::Pending;
                task.updated_at = Utc::now();
                tasks.update_task(&task)?;
                freed.push(task.id);
            }
        }
        // A waiting run asks every second.
        if state.active_locks.len() != before {
            state.updated_at = Utc::now();
            self.write(&state)?;
        }
        Ok(freed)
    }

    /// Only the tasks of a forge that is known to have ended go back to pending. For `forge sync`, which
    /// may run beside anything. Returns the ids.
    pub fn free_of_ended(&self) -> anyhow::Result<Vec<String>> {
        let _exclusive = exclusive(&self.forge_dir)?;
        let tasks = TaskManager::new(&self.forge_dir);
        let mut state = self.load()?;
        let mut freed = Vec::new();
        for mut task in tasks.list_tasks()? {
            let ended = state
                .active_locks
                .get(&task.id)
                .and_then(|lock| lock.holder.as_ref())
                .is_some_and(|holder| !is_running(&self.forge_dir, holder));
            if ended && task.status == TaskStatus::InProgress {
                task.status = TaskStatus::Pending;
                task.updated_at = Utc::now();
                tasks.update_task(&task)?;
                state.active_locks.remove(&task.id);
                freed.push(task.id);
            }
        }
        if !freed.is_empty() {
            state.updated_at = Utc::now();
            self.write(&state)?;
        }
        Ok(freed)
    }

    /// Give a claimed task back, because the user said so: pending again, its files free.
    pub fn give_back(&self, task_id: &str) -> anyhow::Result<()> {
        let _exclusive = exclusive(&self.forge_dir)?;
        let tasks = TaskManager::new(&self.forge_dir);
        let mut task = tasks.get_task(task_id)?;
        let mut state = self.load()?;
        anyhow::ensure!(
            matches!(task.status, TaskStatus::InProgress | TaskStatus::Assigned),
            "{task_id} is not claimed ({:?})",
            task.status
        );
        if let Some(holder) = state
            .active_locks
            .get(task_id)
            .and_then(|l| l.holder.as_ref())
        {
            anyhow::ensure!(
                !is_running(&self.forge_dir, holder),
                "{task_id} is being worked on by a forge that is running; stop that one first"
            );
        }
        state.active_locks.remove(task_id);
        state.updated_at = Utc::now();
        self.write(&state)?;
        task.status = TaskStatus::Pending;
        task.updated_at = Utc::now();
        tasks.update_task(&task)
    }
}

/// Whether two lists name the same file, in any spelling, or a folder and something in it.
fn overlap(root: &Path, a: &[String], b: &[String]) -> bool {
    let named = |list: &[String]| -> Vec<Vec<String>> {
        list.iter()
            .filter(|file| !file.trim().is_empty())
            .map(|file| parts(root, file))
            .collect()
    };
    let b = named(b);
    named(a)
        .iter()
        .any(|a| b.iter().any(|b| a.iter().zip(b).all(|(a, b)| a == b)))
}

/// A file name as the folders from the project down to it. The project itself is no folder at all, and
/// a pattern counts as the folder it is in.
fn parts(root: &Path, file: &str) -> Vec<String> {
    let file = file.trim().replace('\\', "/");
    let end = file.find(['*', '?', '{']).unwrap_or(file.len());
    let plain = match file[..end].rfind('/') {
        Some(slash) if end < file.len() => &file[..slash],
        None if end < file.len() => "",
        _ => &file,
    };
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let path = step_by_step(&root.join(plain));
    // Through a link it is the file the link leads to, as far as the path is there already.
    let mut missing = Vec::new();
    let mut there = path.as_path();
    let real = loop {
        if let Ok(real) = there.canonicalize() {
            break missing
                .iter()
                .rev()
                .fold(real, |path, name| path.join(name));
        }
        match (there.file_name(), there.parent()) {
            (Some(name), Some(parent)) => {
                missing.push(name.to_os_string());
                there = parent;
            }
            _ => break path.clone(),
        }
    };
    // Outside the project the whole path counts, so its folders cannot be mistaken for ours.
    let (outside, below) = match real.strip_prefix(&root) {
        Ok(below) => (None, below),
        Err(_) => (Some("outside".to_string()), real.as_path()),
    };
    let same_in_any_case = cfg!(any(windows, target_os = "macos"));
    outside
        .into_iter()
        .chain(below.components().map(|part| {
            let part = part.as_os_str().to_string_lossy();
            if same_in_any_case {
                part.to_lowercase()
            } else {
                part.into_owned()
            }
        }))
        .collect()
}

/// `a/./b/../c` as `a/c`, without a look at the disk.
fn step_by_step(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

/// The tasks that name no files, as one line for the start of a run: forge cannot see whether these
/// overlap. `None` when every task names its files.
pub fn without_files(tasks: &[Task]) -> Option<String> {
    let open: Vec<&Task> = tasks
        .iter()
        .filter(|t| !matches!(t.status, TaskStatus::Completed | TaskStatus::Failed))
        .collect();
    let silent: Vec<&str> = open
        .iter()
        .filter(|t| t.locked_files.is_empty())
        .map(|t| t.id.as_str())
        .collect();
    if silent.is_empty() || open.len() < 2 {
        return None;
    }
    let more = match silent.len().saturating_sub(5) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    Some(format!(
        "{} of {} open tasks name no files, so forge cannot see whether they overlap: {}{more}. \
         Name them with a line \"Files: src/a.rs\" under the heading in SPEC.md, or run one task at a time.",
        silent.len(),
        open.len(),
        silent
            .iter()
            .take(5)
            .copied()
            .collect::<Vec<_>>()
            .join(", "),
    ))
}

/// What a task waits for, as text: which files, held by which task, since when.
pub fn waits_for(held: &[FileLock]) -> String {
    held.iter()
        .map(|lock| {
            let how = match lock.holder {
                Some(_) => "",
                None => ", claimed through MCP",
            };
            format!(
                "{} held by {} ({}{how})",
                lock.files.join(", "),
                lock.task_id,
                lock.agent
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn same(a: &str, b: &str) -> bool {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("src/deep")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("src", dir.path().join("link")).unwrap();
        let (a, b) = (
            a.replace("ROOT", &dir.path().display().to_string()),
            b.replace("ROOT", &dir.path().display().to_string()),
        );
        let one = overlap(
            dir.path(),
            std::slice::from_ref(&a),
            std::slice::from_ref(&b),
        );
        let other = overlap(
            dir.path(),
            std::slice::from_ref(&b),
            std::slice::from_ref(&a),
        );
        assert_eq!(one, other, "{a} {b}");
        one
    }

    #[test]
    fn one_file_in_two_spellings_is_one_file() {
        for (a, b) in [
            ("src/a.rs", "src/a.rs"),
            ("src/a.rs", "./src/a.rs"),
            ("src/a.rs", "src//./a.rs"),
            ("src/a.rs", "src/deep/../a.rs"),
            ("src/a.rs", "src\\a.rs"),
            ("src/a.rs", " src/a.rs "),
            ("src/a.rs", "ROOT/src/a.rs"),
            // A folder and what is in it, there already or not
            ("src", "src/a.rs"),
            ("src/", "src/deep/new/a.rs"),
            ("new", "new/a.rs"),
            (".", "src/a.rs"),
            // A pattern is the folder it is in
            ("src/*.rs", "src/a.rs"),
            ("src/**/*.rs", "src/deep/a.rs"),
            ("*.md", "README.md"),
            ("src/{a,b}.rs", "src/b.rs"),
            ("app/[id]/page.tsx", "app/[id]/page.tsx"),
        ] {
            assert!(same(a, b), "{a} and {b}");
        }
        #[cfg(unix)]
        assert!(same("link/a.rs", "src/a.rs"));
        for (a, b) in [
            ("src/a.rs", "src/b.rs"),
            ("src/a", "src/ab"),
            ("src/a.rs", "tests/a.rs"),
            ("src/a.rs", "../src/a.rs"),
            ("src/*.rs", "tests/a.rs"),
            ("", "src/a.rs"),
            ("app/[id]/page.tsx", "app/list/page.tsx"),
        ] {
            assert!(!same(a, b), "{a} and {b}");
        }
    }

    fn project(files: &[&[&str]]) -> (tempfile::TempDir, StateManager) {
        let dir = tempfile::TempDir::new().unwrap();
        let forge_dir = dir.path().join(".forge");
        let state = StateManager::new(&forge_dir);
        state.save(&ForgeState::default()).unwrap();
        for (i, files) in files.iter().enumerate() {
            let mut task = Task::new(format!("T-{:03}", i + 1), "A task", "");
            task.locked_files = files.iter().map(|f| f.to_string()).collect();
            task.write_json(&forge_dir).unwrap();
        }
        (dir, state)
    }

    #[test]
    fn of_many_that_ask_at_once_one_gets_the_file() {
        for _ in 0..10 {
            let all: Vec<&[&str]> = vec![&["src/a.rs"]; 8];
            let (_dir, state) = project(&all);
            let forge_dir = &state.forge_dir;
            let got = std::thread::scope(|scope| {
                let asks: Vec<_> = (1..=8)
                    .map(|n| {
                        scope.spawn(move || {
                            StateManager::new(forge_dir)
                                .reserve(&format!("T-{n:03}"), &AgentType::Claude, None, false)
                                .unwrap()
                        })
                    })
                    .collect();
                asks.into_iter()
                    .map(|ask| ask.join().unwrap())
                    .filter(|got| matches!(got, Reserved::Yes(_)))
                    .count()
            });
            assert_eq!(got, 1);
            assert_eq!(state.load().unwrap().active_locks.len(), 1);
        }
    }

    #[test]
    fn other_changes_of_the_state_never_drop_a_reservation() {
        let (_dir, state) = project(&[&["src/a.rs"], &["src/a.rs"]]);
        // What `forge config` does, with a claim between its read and its write.
        let mut read_before = state.load().unwrap();
        let claude = AgentType::Claude;
        let first = state.reserve("T-001", &claude, None, false).unwrap();
        assert!(matches!(first, Reserved::Yes(_)));
        read_before.brain.provider = "openai".into();
        state.save(&read_before).unwrap();
        assert_eq!(state.load().unwrap().brain.provider, "openai");
        state.refresh_task_summary().unwrap();
        let second = state.reserve("T-002", &claude, None, false).unwrap();
        assert!(matches!(second, Reserved::Held(_)), "{second:?}");
    }

    #[test]
    fn a_state_file_of_an_older_forge_still_works() {
        let (_dir, state) = project(&[&["src/a.rs"], &["src/a.rs"]]);
        let claude = AgentType::Claude;
        state.reserve("T-001", &claude, None, false).unwrap();
        let text = std::fs::read_to_string(state.forge_dir.join("state.json")).unwrap();
        assert!(
            !text.contains("holder"),
            "a claim is written as before: {text}"
        );
        let held = state.reserve("T-002", &claude, None, false).unwrap();
        assert!(matches!(held, Reserved::Held(_)), "{held:?}");
    }

    #[test]
    fn a_forge_in_work_cannot_be_given_back_and_a_name_leads_nowhere() {
        let (_dir, state) = project(&[&["src/a.rs"]]);
        let running = Running::start(&state.forge_dir).unwrap();
        let claude = AgentType::Claude;
        state
            .reserve("T-001", &claude, Some(&running), false)
            .unwrap();
        let error = state.give_back("T-001").unwrap_err().to_string();
        assert!(error.contains("stop that one first"), "{error}");
        assert!(state.free_left_behind().unwrap().is_empty());
        assert!(state.free_of_ended().unwrap().is_empty());
        drop(running);
        assert_eq!(state.free_left_behind().unwrap(), ["T-001"]);

        for name in [
            "../../x",
            "forge-../../x",
            "/etc/hosts",
            "forge-/etc/hosts",
            "state.lock",
        ] {
            assert!(!is_running(&state.forge_dir, name), "{name}");
        }
    }

    #[test]
    fn a_task_that_is_tried_again_stays_with_its_forge() {
        let (_dir, state) = project(&[&["src/a.rs"], &["src/a.rs"]]);
        let claude = AgentType::Claude;
        let ours = Running::start(&state.forge_dir).unwrap();
        let theirs = Running::start(&state.forge_dir).unwrap();
        let ask = |id, by| state.reserve(id, &claude, by, false).unwrap();
        assert!(matches!(ask("T-001", Some(&ours)), Reserved::Yes(_)));
        // The dashboard sets it back to pending while the old try may still be at work.
        let tasks = TaskManager::new(&state.forge_dir);
        let mut task = tasks.get_task("T-001").unwrap();
        task.status = TaskStatus::Pending;
        tasks.update_task(&task).unwrap();

        assert!(state.free_left_behind().unwrap().is_empty());
        for id in ["T-001", "T-002"] {
            assert!(matches!(ask(id, Some(&theirs)), Reserved::Held(_)), "{id}");
            assert!(matches!(ask(id, None), Reserved::Held(_)), "{id}");
        }
        assert!(matches!(ask("T-001", Some(&ours)), Reserved::Yes(_)));
    }
}
