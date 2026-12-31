//! Who works on which files: one step that checks and reserves, for every way to start a task.
//!
//! `state.json` holds the reservations (`active_locks`). They change only under a system lock on
//! `.forge/running/state.lock`, so two processes never both read "free". A forge that runs tasks
//! holds a lock on a file of its own there, `Running`. The system drops it when the process ends,
//! also after a crash, and what that forge had reserved is free again.

use super::state::{FileLock, ForgeState, StateManager};
use super::task::{AgentType, Task, TaskManager, TaskStatus};
use super::whole_file::checksum;
use chrono::{DateTime, Utc};
use std::collections::{BTreeSet, HashMap};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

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

/// This process as one that runs tasks. What it reserved is free when it is gone, and with it the
/// agents it gave the lock to, see [`Running::hand_to`].
#[derive(Debug)]
pub struct Running {
    name: String,
    path: PathBuf,
    /// Holds the system lock for as long as it is open. The file stays when this ends: an agent may
    /// have it open still. The next forge removes it.
    file: File,
}

/// System locks were seen not to work, see [`say_no_system_locks`].
static NO_LOCKS: AtomicBool = AtomicBool::new(false);

/// The names of this process, which needs no system lock to know that it runs.
static OURS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn ours() -> std::sync::MutexGuard<'static, Vec<String>> {
    OURS.lock().unwrap_or_else(|broken| broken.into_inner())
}

impl Drop for Running {
    fn drop(&mut self) {
        ours().retain(|name| *name != self.name);
        if NO_LOCKS.load(Ordering::Relaxed) {
            std::fs::remove_file(&self.path).ok(); // nothing else says that it ended
        }
    }
}

/// End a forge as a test does it. A program that another test starts right now has its lock file open too,
/// for a moment.
#[cfg(test)]
pub(crate) fn ended(running: Running, forge_dir: &Path) {
    let name = running.name.clone();
    drop(running);
    for _ in 0..500 {
        if !is_running(forge_dir, &name) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("{name} still counts as running");
}

/// The system lock around one change of `state.json`; dropping it ends it.
pub(crate) struct Exclusive {
    _file: Option<File>,
}

/// Forge's own files here are real ones. A link that came with a project could lead to a file that
/// forge then removes or locks.
fn real(path: &Path) -> anyhow::Result<()> {
    if path.is_symlink() {
        anyhow::bail!("{} is a link; remove it", path.display());
    }
    Ok(())
}

fn folder(forge_dir: &Path) -> anyhow::Result<PathBuf> {
    let dir = forge_dir.join("running");
    real(&dir)?;
    if !dir.exists() {
        std::fs::create_dir_all(&dir)?;
        // Forge commits a finished task with `git add -A`; these files are never part of it.
        std::fs::write(dir.join(".gitignore"), "*\n")?;
    }
    Ok(dir)
}

fn open(path: &Path) -> anyhow::Result<File> {
    real(path)?;
    Ok(OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?)
}

/// Whether the system lock this process has on a file keeps a second one out. Some network folders
/// say yes to both.
fn keeps_out(path: &Path) -> bool {
    open(path).is_ok_and(|second| matches!(second.try_lock(), Err(TryLockError::WouldBlock)))
}

/// Say once that system locks do not work here, instead of acting as if they did.
fn say_no_system_locks(why: &str) {
    static SAID: OnceLock<()> = OnceLock::new();
    NO_LOCKS.store(true, Ordering::Relaxed);
    SAID.get_or_init(|| {
        eprintln!(
            "forge: this folder has no system file locks ({why}). Tasks of this one forge are \
             still kept apart. Do not start a second forge or an MCP client in this project. After a \
             crash, delete .forge/running so that the tasks it had can start again."
        );
    });
}

pub(crate) fn exclusive(forge_dir: &Path) -> anyhow::Result<Exclusive> {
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

/// Whether this is the name of a forge. It can come from `state.json`, which can be a stranger's.
fn is_name(name: &str) -> bool {
    name.strip_prefix("forge-")
        .is_some_and(|id| uuid::Uuid::try_parse(id).is_ok())
}

impl Running {
    pub fn start(forge_dir: &Path) -> anyhow::Result<Self> {
        let _exclusive = exclusive(forge_dir)?;
        let dir = folder(forge_dir)?;
        // Files of forges that ended.
        for entry in std::fs::read_dir(&dir)?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_name(&name) && !is_running(forge_dir, &name) {
                std::fs::remove_file(entry.path()).ok();
            }
        }
        let name = format!("forge-{}", uuid::Uuid::new_v4());
        let path = dir.join(&name);
        let file = open(&path)?;
        if let Err(e) = file.try_lock() {
            say_no_system_locks(&e.to_string());
        }
        ours().push(name.clone());
        Ok(Self { name, path, file })
    }

    /// Whether this reservation is one of this forge.
    pub fn has(&self, lock: &FileLock) -> bool {
        lock.holder.as_ref() == Some(&self.name)
    }

    /// Let an agent hold the lock too. When forge alone dies, its files stay reserved until the agent
    /// is done. Not on Windows, and not for an agent in a terminal of the dashboard, which ends with it.
    pub fn hand_to(&self, agent: &mut Command) {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            use std::os::unix::process::CommandExt;
            let fd = self.file.as_raw_fd();
            // SAFETY: runs in the new process before the agent starts. `fcntl` may be called there,
            // and it only clears the flag that would close this file.
            unsafe {
                agent.pre_exec(move || match libc::fcntl(fd, libc::F_SETFD, 0) {
                    -1 => Err(std::io::Error::last_os_error()),
                    _ => Ok(()),
                });
            }
        }
        #[cfg(not(unix))]
        let _ = (agent, &self.file);
    }
}

/// Whether the forge with this name, or an agent it started, still runs.
fn is_running(forge_dir: &Path, name: &str) -> bool {
    if !is_name(name) {
        return false;
    }
    if ours().iter().any(|own| own == name) {
        return true;
    }
    let path = forge_dir.join("running").join(name);
    if real(&path).is_err() {
        return false;
    }
    match File::open(&path) {
        Ok(file) => match file.try_lock() {
            // Without system locks this says nothing. Then a forge ended when its file is gone.
            Ok(()) => NO_LOCKS.load(Ordering::Relaxed),
            Err(TryLockError::WouldBlock) => true,
            // No system locks here. Better wait for a forge that is gone than disturb one that is not.
            Err(TryLockError::Error(_)) => true,
        },
        Err(e) => e.kind() != ErrorKind::NotFound,
    }
}

/// Whether a reservation still counts. That of a forge lasts until this forge ends it, or is gone:
/// the task may be reported as done, or be moved away, while its agent still works. A claim through
/// MCP has no process behind it and lasts until the task is finished or given back.
pub(super) fn is_live(forge_dir: &Path, lock: &FileLock, status: Option<&TaskStatus>) -> bool {
    match &lock.holder {
        Some(holder) => is_running(forge_dir, holder),
        // An older forge writes no holder. As before, its task does not outlive the next start.
        None => status == Some(&TaskStatus::Assigned),
    }
}

/// The task with exactly this id. On a disk that ignores letter case, `t-001` opens the file of T-001.
fn task_named(tasks: &TaskManager, task_id: &str) -> anyhow::Result<Task> {
    let task = tasks.get_task(task_id)?;
    anyhow::ensure!(task.id == task_id, "there is no task {}", shown(task_id));
    Ok(task)
}

/// Tasks and reservations as they stood at one moment, see [`StateManager::look`].
#[derive(Debug)]
pub struct Look {
    pub tasks: Vec<Task>,
    pub locks: HashMap<String, FileLock>,
    /// The tasks a forge left behind when it ended; they are pending again.
    pub freed: Vec<String>,
    root: PathBuf,
}

/// What waiting tasks wait for, see [`Look::in_the_way`].
#[derive(Debug, Default)]
pub struct InTheWay {
    /// A forge that runs works on one of them. It will finish, or be noticed as gone.
    pub forge: bool,
    /// Tasks claimed through MCP. Such a claim can stay for ever.
    pub claims: Vec<String>,
}

impl Look {
    /// The reservations that keep this task from its files, its own among them: then another forge is
    /// about to try it again.
    fn holds(&self, task: &Task) -> impl Iterator<Item = &FileLock> {
        let wanted = named(&self.root, &task.locked_files);
        self.locks.values().filter(move |lock| {
            lock.task_id == task.id || overlap(&named(&self.root, &lock.files), &wanted)
        })
    }

    /// Whether one of these tasks has all it needs, and nobody holds its files.
    pub fn can_start(&self, these: impl Fn(&Task) -> bool) -> bool {
        let done: Vec<String> = self
            .tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Completed)
            .map(|t| t.id.clone())
            .collect();
        self.tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Pending && these(t) && !t.is_blocked(&done))
            .any(|t| self.holds(t).next().is_none())
    }

    /// Whether this is the end: nobody works on a task, and none can start.
    pub fn is_over(&self) -> bool {
        self.is_over_without(|_| false)
    }

    /// [`Look::is_over`], where some tasks will not be started.
    pub(crate) fn is_over_without(&self, left_out: impl Fn(&Task) -> bool) -> bool {
        let taken = |t: &Task| matches!(t.status, TaskStatus::Assigned | TaskStatus::InProgress);
        self.locks.is_empty() && !self.tasks.iter().any(taken) && !self.can_start(|t| !left_out(t))
    }

    /// What keeps the pending ones of these tasks from starting: a task they need, directly or through
    /// others, or one that holds their files. Work that none of them waits for is not counted.
    pub fn in_the_way(&self, these: impl Fn(&Task) -> bool) -> InTheWay {
        let waits = |t: &&Task| matches!(t.status, TaskStatus::Pending | TaskStatus::Blocked);
        let mut todo: Vec<&Task> = self.tasks.iter().filter(|t| waits(t) && these(t)).collect();
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        while let Some(task) = todo.pop() {
            seen.extend(self.holds(task).map(|lock| lock.task_id.as_str()));
            for id in &task.depends_on {
                if seen.insert(id) {
                    todo.extend(self.tasks.iter().filter(|t| t.id == *id).filter(waits));
                }
            }
        }
        let is_claimed = |id: &str| {
            self.tasks
                .iter()
                .any(|t| t.id == id && t.status == TaskStatus::Assigned)
        };
        InTheWay {
            forge: seen.iter().any(|id| {
                self.locks
                    .get(*id)
                    .is_some_and(|lock| lock.holder.is_some())
            }),
            claims: seen
                .iter()
                .filter(|id| is_claimed(id))
                .map(|id| id.to_string())
                .collect(),
        }
    }
}

/// For the tests: `FORGE_TEST_LOOK` names a folder. With a file `stop` in it, forge says there that it
/// looks, and goes on when it is told to, so that something can happen at this very moment. Not in a
/// release.
fn pause_for_a_test() {
    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os("FORGE_TEST_LOOK").map(PathBuf::from)
        && dir.join("stop").exists()
    {
        std::fs::write(dir.join("looking"), "").ok();
        // The other agents of this forge go on meanwhile.
        tokio::task::block_in_place(|| {
            while dir.exists() && !dir.join("look-on").exists() {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        });
    }
}

impl StateManager {
    fn root(&self) -> &Path {
        match self.forge_dir.parent() {
            Some(root) if !root.as_os_str().is_empty() => root,
            _ => Path::new("."),
        }
    }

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
        self.reserve_with(task_id, agent, running, again)
            .map(|(reserved, _)| reserved)
    }

    /// [`StateManager::reserve`] for an agent that claims a task through MCP, with the claim and its mark.
    /// Only this answer has the mark, see [`FileLock::mark`].
    pub(crate) fn claim(
        &self,
        task_id: &str,
        agent: &AgentType,
    ) -> anyhow::Result<(Reserved, Option<(FileLock, String)>)> {
        self.reserve_with(task_id, agent, None, false)
    }

    fn reserve_with(
        &self,
        task_id: &str,
        agent: &AgentType,
        running: Option<&Running>,
        again: bool,
    ) -> anyhow::Result<(Reserved, Option<(FileLock, String)>)> {
        let _exclusive = exclusive(&self.forge_dir)?;
        let tasks = TaskManager::new(&self.forge_dir);
        let mut task = task_named(&tasks, task_id)?;
        let mut state = self.load()?;
        self.drop_dead(&mut state, &tasks);

        let own = state.active_locks.get(task_id);
        let can_start = match task.status {
            TaskStatus::Pending => true,
            // Claimed through MCP; an older forge kept no entry when the task names no files.
            TaskStatus::Assigned => false,
            _ => again && own.is_none(),
        };
        if !can_start {
            return Ok((Reserved::NotPending(task.status), None));
        }
        // Pending with a reservation: the forge that has it is about to try it again.
        if let Some(lock) = own
            && lock.holder.as_deref() != running.map(|r| r.name.as_str())
        {
            return Ok((Reserved::Held(vec![lock.clone()]), None));
        }

        let root = self.root();
        let wanted = named(root, &task.locked_files);
        let mut held: Vec<FileLock> = state
            .active_locks
            .values()
            .filter(|lock| lock.task_id != task_id && overlap(&named(root, &lock.files), &wanted))
            .cloned()
            .collect();
        if !held.is_empty() {
            held.sort_by(|a, b| a.task_id.cmp(&b.task_id));
            return Ok((Reserved::Held(held), None));
        }

        let mark = uuid::Uuid::new_v4().simple().to_string()[..12].to_string();
        let lock = FileLock {
            task_id: task_id.to_string(),
            agent: agent.clone(),
            locked_at: Utc::now(),
            files: task.locked_files.clone(),
            holder: running.map(|r| r.name.clone()),
            mark: running.is_none().then(|| checksum(&mark)),
        };
        state.active_locks.insert(task_id.to_string(), lock.clone());
        state.done_marks.remove(task_id);
        state.updated_at = Utc::now();
        self.write(&state)?;

        let before = task.clone();
        task.status = match running {
            Some(_) => TaskStatus::InProgress,
            None => TaskStatus::Assigned,
        };
        task.assigned_to = Some(agent.clone());
        task.updated_at = Utc::now();
        if let Err(e) = tasks.update_task(&task) {
            // One of its two files may be written already.
            tasks.update_task(&before).ok();
            state.active_locks.remove(task_id);
            self.write(&state)?;
            return Err(e);
        }
        Ok((Reserved::Yes(Box::new(task)), Some((lock, mark))))
    }

    /// End what [`StateManager::reserve`] began: change the task and free its files, in one step.
    /// `None` when the task is with somebody else by now; then nothing changes.
    pub fn end(
        &self,
        task_id: &str,
        running: Option<&Running>,
        change: impl FnOnce(&mut Task),
    ) -> anyhow::Result<Option<Task>> {
        let _exclusive = exclusive(&self.forge_dir)?;
        let mut state = self.load()?;
        if let Some(lock) = state.active_locks.get(task_id)
            && lock.holder.as_deref() != running.map(|r| r.name.as_str())
        {
            return Ok(None);
        }
        let tasks = TaskManager::new(&self.forge_dir);
        // Its files are free in any case, also when the task itself cannot be read or written.
        let changed = tasks.get_task(task_id).and_then(|mut task| {
            change(&mut task);
            task.updated_at = Utc::now();
            tasks.update_task(&task)?;
            Ok(task)
        });
        let had = state.active_locks.remove(task_id).is_some();
        let done = |task: &Task| task.status == TaskStatus::Completed;
        let was_given_back =
            changed.as_ref().is_ok_and(done) && state.given_back.remove(task_id).is_some();
        if had || was_given_back {
            state.updated_at = Utc::now();
            self.write(&state)?;
        }
        changed.map(Some)
    }

    /// An agent reports its task as done, through MCP. The files are free with it, unless a forge runs
    /// the task: then its agent may have more to do, and that forge ends it.
    ///
    /// `Err` with the claim that stands now when the report comes from a claim before it: the user gave
    /// that one back, and somebody else has the task. `agent` is who the report says did it, `since`
    /// when the reporting server claimed the task, as far as either is known.
    pub fn report_done(
        &self,
        task_id: &str,
        agent: Option<&AgentType>,
        since: Option<DateTime<Utc>>,
        change: impl FnOnce(&mut Task),
    ) -> anyhow::Result<Result<Task, FileLock>> {
        match self.report_done_with(task_id, agent, since, None, change)? {
            Ok(task) => Ok(Ok(task)),
            Err(Some(lock)) => Ok(Err(lock)),
            Err(None) => anyhow::bail!("this claim of {} does not stand", shown(task_id)),
        }
    }

    /// [`StateManager::report_done`] with the mark that came with the claim. The right one counts from
    /// any connection; another one never does. A task that was given back since it was last done needs
    /// it, unless the report comes from the server that made the claim: a second session of the same
    /// agent has the same name. `Err(None)`: nobody has the task, and it is not the claim it was
    /// finished with.
    pub(crate) fn report_done_with(
        &self,
        task_id: &str,
        agent: Option<&AgentType>,
        since: Option<DateTime<Utc>>,
        mark: Option<&str>,
        change: impl FnOnce(&mut Task),
    ) -> anyhow::Result<Result<Task, Option<FileLock>>> {
        let _exclusive = exclusive(&self.forge_dir)?;
        let tasks = TaskManager::new(&self.forge_dir);
        let mut task = task_named(&tasks, task_id)?;
        let mut state = self.load()?;
        self.drop_dead(&mut state, &tasks);
        let lock = state.active_locks.get(task_id);
        let mark = mark.map(checksum);
        let refused = match (mark.as_ref(), lock) {
            // An older forge that wrote the state since then has dropped the mark.
            (Some(_), Some(lock)) if lock.mark.is_none() && lock.holder.is_none() => false,
            (Some(_), Some(lock)) => lock.mark != mark,
            (Some(mark), None) => state.done_marks.get(task_id) != Some(mark),
            (None, None) => false,
            (None, Some(lock)) => {
                let before = state.given_back.get(task_id);
                let was_his = agent.is_some_and(|a| *a != lock.agent && before == Some(a));
                // An agent that forge started has a server of its own, which claimed nothing.
                let needs_mark = before.is_some() && lock.mark.is_some();
                was_his || since.map_or(needs_mark, |since| since != lock.locked_at)
            }
        };
        if refused {
            return Ok(Err(lock.cloned()));
        }
        change(&mut task);
        tasks.update_task(&task)?;
        if state
            .active_locks
            .get(task_id)
            .is_some_and(|lock| lock.holder.is_none())
            && let Some(lock) = state.active_locks.remove(task_id)
            && let Some(mark) = lock.mark
        {
            state.done_marks.insert(task_id.to_string(), mark);
        }
        state.given_back.remove(task_id);
        state.updated_at = Utc::now();
        self.write(&state)?;
        Ok(Ok(task))
    }

    /// Change a task that nobody has reserved, such as who it is for. `change` says whether it did.
    pub fn change_free(
        &self,
        task_id: &str,
        change: impl FnOnce(&mut Task) -> bool,
    ) -> anyhow::Result<bool> {
        let _exclusive = exclusive(&self.forge_dir)?;
        let tasks = TaskManager::new(&self.forge_dir);
        let mut task = tasks.get_task(task_id)?;
        if self.load()?.active_locks.contains_key(task_id) || !change(&mut task) {
            return Ok(false);
        }
        task.updated_at = Utc::now();
        tasks.update_task(&task)?;
        Ok(true)
    }

    /// Free the files of finished tasks, as far as no forge still works on them. Returns the ids.
    pub fn free_finished(&self) -> anyhow::Result<Vec<String>> {
        let _exclusive = exclusive(&self.forge_dir)?;
        let tasks = TaskManager::new(&self.forge_dir);
        let mut state = self.load()?;
        let mut freed: Vec<String> = Vec::new();
        for (id, lock) in &state.active_locks {
            let finished = tasks
                .get_task(id)
                .is_ok_and(|t| matches!(t.status, TaskStatus::Completed | TaskStatus::Failed));
            if finished && !is_live(&self.forge_dir, lock, None) {
                freed.push(id.clone());
            }
        }
        freed.sort();
        if !freed.is_empty() {
            state.active_locks.retain(|id, _| !freed.contains(id));
            state.updated_at = Utc::now();
            self.write(&state)?;
        }
        Ok(freed)
    }

    /// Free the files of tasks of this forge that are finished and that it is not `busy` with.
    pub fn free_done(&self, running: &Running, busy: impl Fn(&str) -> bool) -> anyhow::Result<()> {
        let _exclusive = exclusive(&self.forge_dir)?;
        let tasks = TaskManager::new(&self.forge_dir);
        let mut state = self.load()?;
        let before = state.active_locks.len();
        state.active_locks.retain(|id, lock| {
            lock.holder.as_ref() != Some(&running.name)
                || busy(id)
                || !tasks
                    .get_task(id)
                    .is_ok_and(|t| matches!(t.status, TaskStatus::Completed | TaskStatus::Failed))
        });
        if state.active_locks.len() != before {
            state.updated_at = Utc::now();
            self.write(&state)?;
        }
        Ok(())
    }

    /// Runs `work` while nobody can start a task, and only when nobody works on one.
    pub(super) fn while_nobody_works<T>(
        &self,
        work: impl FnOnce() -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let _exclusive = exclusive(&self.forge_dir)?;
        self.nobody_works()?;
        work()
    }

    /// An error that names the tasks somebody works on. A claim counts also without a reservation: up to
    /// v1.8.9 there was none when the task names no files.
    pub fn nobody_works(&self) -> anyhow::Result<()> {
        if !self.state_path().exists() {
            return Ok(());
        }
        let mut state = self.load()?;
        let tasks = TaskManager::new(&self.forge_dir);
        self.drop_dead(&mut state, &tasks);
        let mut ids: BTreeSet<String> = state.active_locks.keys().map(|id| shown(id)).collect();
        for task in tasks.list_tasks()? {
            if task.status == TaskStatus::Assigned {
                ids.insert(shown(&task.id));
            }
        }
        let ids: Vec<String> = ids.into_iter().collect();
        anyhow::ensure!(
            ids.is_empty(),
            "still being worked on: {}. Wait for them, or give a claim back with: forge sync --give-back <TASK>",
            ids.join(", ")
        );
        Ok(())
    }

    /// Tasks that a forge left behind when it ended go back to pending, and their files are free.
    /// Tasks of a forge that still runs, and claims through MCP, stay. Returns the ids.
    pub fn free_left_behind(&self) -> anyhow::Result<Vec<String>> {
        Ok(self.look()?.freed)
    }

    /// Tasks and reservations from one moment. Who decides whether to wait or to give up needs both, and
    /// read one after the other they can miss a task that ends in between. Frees first what
    /// [`StateManager::free_left_behind`] does.
    pub fn look(&self) -> anyhow::Result<Look> {
        let _exclusive = exclusive(&self.forge_dir)?;
        let manager = TaskManager::new(&self.forge_dir);
        let mut state = self.load()?;
        let before = state.active_locks.len();
        self.drop_dead(&mut state, &manager);
        pause_for_a_test();
        let mut tasks = manager.list_tasks()?;
        let mut freed = Vec::new();
        for task in &mut tasks {
            // A claim through MCP before v1.9 left no entry when the task named no files.
            if task.status == TaskStatus::InProgress && !state.active_locks.contains_key(&task.id) {
                task.status = TaskStatus::Pending;
                task.updated_at = Utc::now();
                manager.update_task(task)?;
                freed.push(task.id.clone());
            }
        }
        // A waiting run asks every second.
        if state.active_locks.len() != before {
            state.updated_at = Utc::now();
            self.write(&state)?;
        }
        Ok(Look {
            tasks,
            locks: state.active_locks,
            freed,
            root: self.root().to_path_buf(),
        })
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

    /// Name the files of a task, or with an empty list only return it. Not while somebody works on it:
    /// what is reserved is what counts then.
    pub fn files_of(&self, task_id: &str, files: Vec<String>) -> anyhow::Result<Task> {
        let show = files.is_empty();
        self.by_hand(task_id, "Name its files", |task| {
            if show {
                return Ok(false);
            }
            anyhow::ensure!(
                task.status != TaskStatus::Completed,
                "{task_id} is finished, so it needs no files"
            );
            task.locked_files = files;
            Ok(true)
        })
    }

    /// Changes what the spec says about a task that is there, because the user said so. `keep`: the task
    /// stays as it is, which a finished one can too.
    pub fn text_of(
        &self,
        task_id: &str,
        keep: bool,
        change: impl FnOnce(&mut Task) -> anyhow::Result<bool>,
    ) -> anyhow::Result<Task> {
        self.by_hand(task_id, "Change its text", |task| {
            anyhow::ensure!(
                keep || task.status != TaskStatus::Completed,
                "{task_id} is finished. Give new work a heading of its own in the spec"
            );
            change(task)
        })
    }

    /// Changes a task that nobody works on, as its file is at this moment. `change` returns whether there
    /// is something to write.
    fn by_hand(
        &self,
        task_id: &str,
        what: &str,
        change: impl FnOnce(&mut Task) -> anyhow::Result<bool>,
    ) -> anyhow::Result<Task> {
        let _exclusive = exclusive(&self.forge_dir)?;
        let tasks = TaskManager::new(&self.forge_dir);
        let Some((mut task, before)) = tasks.with_text(task_id)? else {
            anyhow::bail!("there is no task {}", shown(task_id));
        };
        if !change(&mut task)? {
            return Ok(task);
        }
        let taken = matches!(task.status, TaskStatus::Assigned | TaskStatus::InProgress);
        let reserved = self
            .load()?
            .active_locks
            .get(task_id)
            .is_some_and(|lock| is_live(&self.forge_dir, lock, Some(&task.status)));
        anyhow::ensure!(
            !taken && !reserved,
            "somebody works on {task_id}. {what} when it is free again; `forge sync --give-back \
             {task_id}` gives back one that an agent claimed and will not finish"
        );
        task.updated_at = Utc::now();
        tasks.update_unless_changed(&task, &before)?;
        Ok(task)
    }

    /// Give a claimed task back, because the user said so: pending again, its files free.
    pub fn give_back(&self, task_id: &str) -> anyhow::Result<()> {
        let _exclusive = exclusive(&self.forge_dir)?;
        let tasks = TaskManager::new(&self.forge_dir);
        let mut task = task_named(&tasks, task_id)?;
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
                "{task_id} is being worked on by a forge, or by an agent it started; stop that one first"
            );
        }
        let had = state
            .active_locks
            .get(task_id)
            .map(|lock| lock.agent.clone());
        if let Some(agent) = had.or_else(|| task.assigned_to.clone()) {
            state.given_back.insert(task_id.to_string(), agent);
        }
        // The task first: a pending task without a forge holds nothing, so half of this is enough.
        task.status = TaskStatus::Pending;
        task.updated_at = Utc::now();
        tasks.update_task(&task)?;
        state.active_locks.remove(task_id);
        state.updated_at = Utc::now();
        self.write(&state)
    }
}

/// Whether two lists name the same file, or a folder and something in it.
fn overlap(a: &[Vec<String>], b: &[Vec<String>]) -> bool {
    a.iter()
        .any(|a| b.iter().any(|b| a.iter().zip(b).all(|(a, b)| a == b)))
}

/// The files of a task, each as its [`parts`].
fn named(root: &Path, files: &[String]) -> Vec<Vec<String>> {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    files
        .iter()
        .filter(|file| !file.trim().is_empty())
        .map(|file| parts(&root, file))
        .collect()
}

/// A file name as the folders from the project down to it, whatever its spelling. The project itself
/// is no folder at all, and a pattern counts as the folder it is in. The names are only compared;
/// forge never opens such a file. In doubt two files count as one, and their tasks wait for each other.
fn parts(root: &Path, file: &str) -> Vec<String> {
    let file = file.trim().replace('\\', "/");
    let end = file.find(['*', '?', '{']).unwrap_or(file.len());
    let plain = match file[..end].rfind('/') {
        Some(slash) if end < file.len() => &file[..slash],
        None if end < file.len() => "",
        _ => &file,
    };
    let mut path = PathBuf::new();
    for part in root.join(plain).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                path.pop();
            }
            part => path.push(part),
        }
        // Through a link it is the file the link leads to, and `..` is the folder above that one.
        if let Ok(real) = path.canonicalize() {
            path = real;
        }
    }
    // Outside the project the whole path counts, so its folders cannot be mistaken for ours.
    let (outside, below) = match path.strip_prefix(root) {
        Ok(below) => (None, below),
        Err(_) => (Some("outside/".to_string()), path.as_path()),
    };
    outside
        .into_iter()
        .chain(below.components().map(|part| {
            // Many disks take A.rs and a.rs for one file, a Windows drive below Linux among them.
            part.as_os_str().to_string_lossy().to_lowercase()
        }))
        .collect()
}

/// Text from the project for the terminal: no control characters, and not too long.
pub(crate) fn shown(text: &str) -> String {
    let mut out: String = text
        .chars()
        .take(200)
        .flat_map(char::escape_debug)
        .collect();
    if text.chars().nth(200).is_some() {
        out += "...";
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
        .filter(|t| t.locked_files.iter().all(|file| file.trim().is_empty()))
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
         Name them one by one with `forge task files {} src/a.rs`, or put a line \"Files: src/a.rs\" under \
         each heading in SPEC.md and run `forge plan --generate` again. Or run one task at a time.",
        silent.len(),
        open.len(),
        silent
            .iter()
            .take(5)
            .map(|id| shown(id))
            .collect::<Vec<_>>()
            .join(", "),
        shown(silent[0]),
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
                shown(&lock.files.join(", ")),
                shown(&lock.task_id),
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
        {
            std::os::unix::fs::symlink("src", dir.path().join("link")).unwrap();
            std::os::unix::fs::symlink("src/deep", dir.path().join("deep")).unwrap();
        }
        let (a, b) = (
            a.replace("ROOT", &dir.path().display().to_string()),
            b.replace("ROOT", &dir.path().display().to_string()),
        );
        let (a_parts, b_parts) = (
            named(dir.path(), std::slice::from_ref(&a)),
            named(dir.path(), std::slice::from_ref(&b)),
        );
        let one = overlap(&a_parts, &b_parts);
        let other = overlap(&b_parts, &a_parts);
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
            ("src/A.rs", "src/a.rs"),
        ] {
            assert!(same(a, b), "{a} and {b}");
        }
        #[cfg(unix)]
        {
            assert!(same("link/a.rs", "src/a.rs"));
            assert!(same("deep/../a.rs", "src/a.rs"), "above the real folder");
            assert!(!same("deep/../a.rs", "a.rs"));
        }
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
        ended(running, &state.forge_dir);
        assert_eq!(state.free_left_behind().unwrap(), ["T-001"]);

        for name in [
            "../../x",
            "forge-../../x",
            "/etc/hosts",
            "forge-/etc/hosts",
            "forge-notes.md",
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
        assert!(state.files_of("T-001", vec!["src/b.rs".into()]).is_err());
        for id in ["T-001", "T-002"] {
            assert!(matches!(ask(id, Some(&theirs)), Reserved::Held(_)), "{id}");
            assert!(matches!(ask(id, None), Reserved::Held(_)), "{id}");
        }
        assert!(matches!(ask("T-001", Some(&ours)), Reserved::Yes(_)));
    }

    #[test]
    fn who_ends_a_task_ends_only_what_is_his() {
        let (_dir, state) = project(&[&["src/a.rs"], &["src/a.rs"]]);
        let claude = AgentType::Claude;
        let first = Running::start(&state.forge_dir).unwrap();
        let second = Running::start(&state.forge_dir).unwrap();
        let tasks = TaskManager::new(&state.forge_dir);
        let done = |task: &mut Task| task.status = TaskStatus::Completed;
        let ask = |by| state.reserve("T-001", &claude, Some(by), true).unwrap();

        assert!(matches!(ask(&first), Reserved::Yes(_)));
        // The agent reports the task as done through MCP and still works: the files stay.
        let mut task = tasks.get_task("T-001").unwrap();
        done(&mut task);
        tasks.update_task(&task).unwrap();
        state.unlock_files("T-001").unwrap();
        assert!(state.free_finished().unwrap().is_empty());
        assert!(state.while_nobody_works(|| Ok(())).is_err());
        assert!(!state.look().unwrap().is_over());
        assert!(matches!(ask(&second), Reserved::NotPending(_)));
        assert!(matches!(
            state.reserve("T-002", &claude, Some(&second), false),
            Ok(Reserved::Held(_))
        ));

        assert!(state.end("T-001", Some(&second), done).unwrap().is_none());
        assert!(state.end("T-001", Some(&first), done).unwrap().is_some());
        state.nobody_works().unwrap();
        // It is started again. The first one, late, takes nothing away.
        assert!(matches!(ask(&second), Reserved::Yes(_)));
        assert!(state.end("T-001", Some(&first), done).unwrap().is_none());
        assert_eq!(
            tasks.get_task("T-001").unwrap().status,
            TaskStatus::InProgress
        );
        assert!(!state.change_free("T-001", |_| true).unwrap());
    }

    #[test]
    fn a_claim_of_an_older_forge_without_files_stays() {
        let (_dir, state) = project(&[&[]]);
        let tasks = TaskManager::new(&state.forge_dir);
        let mut task = tasks.get_task("T-001").unwrap();
        task.status = TaskStatus::Assigned; // v1.8.9 wrote no lock then
        tasks.update_task(&task).unwrap();
        let running = Running::start(&state.forge_dir).unwrap();
        let claude = AgentType::Claude;
        let got = state
            .reserve("T-001", &claude, Some(&running), true)
            .unwrap();
        assert!(matches!(got, Reserved::NotPending(_)), "{got:?}");
        assert!(state.free_left_behind().unwrap().is_empty());
        assert!(state.files_of("T-001", vec!["src/b.rs".into()]).is_err());
        assert!(!state.look().unwrap().is_over());
        state.give_back("T-001").unwrap();
        assert_eq!(tasks.get_task("T-001").unwrap().status, TaskStatus::Pending);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_place_of_the_lock_files_is_refused() {
        for name in ["running", "running/state.lock"] {
            let (dir, state) = project(&[&["src/a.rs"]]);
            let path = state.forge_dir.join(name);
            std::fs::remove_dir_all(&path)
                .or_else(|_| std::fs::remove_file(&path))
                .unwrap();
            let notes = dir.path().join("forge-notes.md");
            std::fs::write(&notes, "mine").unwrap();
            std::os::unix::fs::symlink(dir.path(), &path).unwrap();
            let error = Running::start(&state.forge_dir).unwrap_err().to_string();
            assert!(error.contains("is a link"), "{name}: {error}");
            assert!(notes.exists());
        }
    }
}
