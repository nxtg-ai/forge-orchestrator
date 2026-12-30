//! tmux driver — vendored from cosmux v0.4.2 `tmux.rs`.
//!
//! # The test-isolation seam
//!
//! Upstream calls `Command::new("tmux")` directly, so any test would drive the operator's **live**
//! tmux server and could create or kill real fleet sessions. Every invocation here routes through
//! [`tmux_command`], which honours `FORGE_POD_TMUX_SOCKET` and prepends `-L <socket>` — the same
//! shape as the store seam in [`super::state`]: production behaviour is unchanged (no `-L`, the
//! default server), and tests point at a private throwaway server.
//!
//! The command **construction** is pure and separately tested ([`spawn_plan`]), so the argument
//! sequence for the 14 live pod shapes is verifiable without any tmux server at all.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use super::adopt::{HookOwner, classify_hook};
use super::config::{PodConfig, Window, pane_dir};
use super::error::{PodError, Result};

/// Points tmux at a private server. Test isolation only — unset in production.
pub const TMUX_SOCKET_ENV: &str = "FORGE_POD_TMUX_SOCKET";

/// Build a `tmux` command carrying the socket override when one is set.
fn tmux_command() -> Command {
    let mut cmd = Command::new("tmux");
    if let Some(socket) = std::env::var_os(TMUX_SOCKET_ENV)
        && !socket.is_empty()
    {
        cmd.arg("-L").arg(socket);
    }
    cmd
}

/// Tri-state result of a session-existence probe. Only [`Existence::ConfirmedAbsent`] is a benign
/// "nothing to recover"; [`Existence::Error`] means the server was unreachable and must surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Existence {
    Present,
    ConfirmedAbsent,
    Error(String),
}

/// What tmux says it has: the socket it answered on, or would have, and the names of its sessions.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Asked {
    pub socket: Option<String>,
    /// Which run of that tmux: a new one gives out the ids of windows from the start again.
    pub server: Option<String>,
    pub sessions: Vec<String>,
}

/// The answer of tmux when no server runs: no session is left, on this socket. `None` for any other
/// failure, which says nothing about the sessions.
fn no_server(stderr: &str) -> Option<Asked> {
    let line = stderr.trim();
    let socket = line.strip_prefix("no server running on ").or_else(|| {
        line.strip_prefix("error connecting to ")?
            .strip_suffix(" (No such file or directory)")
    })?;
    Some(Asked {
        socket: Some(socket.to_string()),
        server: None,
        sessions: Vec::new(),
    })
}

/// The tmux option that says which pane of the pod file a pane is: `<window>.<pane>.<session id>`, both
/// counted from 0. A pane keeps it when it moves, when its window gets another name, and when it is
/// started again. The id of the session: a pane can be moved into another pod.
pub const PANE_MARK: &str = "@forge_pane";

pub struct Tmux;

impl Tmux {
    /// All sessions, and which tmux that is. A server that does not run has none; one that does not
    /// answer is an error.
    pub fn ask() -> Result<Asked> {
        // It can also end between the two questions.
        match Self::ask_running() {
            Err(PodError::TmuxFailed { cmd, code, stderr }) => {
                no_server(&stderr).ok_or(PodError::TmuxFailed { cmd, code, stderr })
            }
            other => other,
        }
    }

    fn ask_running() -> Result<Asked> {
        let out = Self::run(&["list-sessions", "-F", "#{session_name}"])?;
        let sessions = String::from_utf8_lossy(&out.stdout);
        let sessions = sessions.lines().map(String::from).collect();
        let out = Self::run(&[
            "display-message",
            "-p",
            "#{pid}.#{start_time} #{socket_path}",
        ])?;
        let said = String::from_utf8_lossy(&out.stdout);
        let (server, socket) = said.trim_end().split_once(' ').unwrap_or_default();
        let some = |text: &str| (!text.is_empty()).then(|| text.to_string());
        Ok(Asked {
            socket: some(socket),
            server: some(server),
            sessions,
        })
    }

    /// Probe for tmux. A missing binary is a *clear degradation*, not a panic — the Lego Snap
    /// rule: forge's other commands keep working when tmux is absent.
    pub fn ensure_installed() -> Result<()> {
        match tmux_command().arg("-V").output() {
            Ok(out) if out.status.success() => Ok(()),
            _ => Err(PodError::TmuxNotFound),
        }
    }

    pub fn is_installed() -> bool {
        Self::ensure_installed().is_ok()
    }

    pub fn run(args: &[&str]) -> Result<Output> {
        tracing::debug!("tmux {}", args.join(" "));
        let ask = || {
            tmux_command()
                .args(args)
                .output()
                .map_err(|e| PodError::TmuxFailed {
                    cmd: format!("tmux {}", args.join(" ")),
                    code: -1,
                    stderr: e.to_string(),
                })
        };
        let mut out = ask()?;
        // The server ends with its last session. Asked in that moment it breaks off; asked again, there is
        // none, or a new one. What it was told is gone with it, so nothing happens twice.
        for _ in 0..20 {
            if out.status.success() || !out.stderr.starts_with(b"server exited unexpectedly") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
            out = ask()?;
        }
        if !out.status.success() {
            return Err(PodError::TmuxFailed {
                cmd: format!("tmux {}", args.join(" ")),
                code: out.status.code().unwrap_or(-1),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            });
        }
        Ok(out)
    }

    /// The tmux id (`$3`) of the session with exactly this name, `None` when there is none.
    ///
    /// Every other lookup goes through here. `-t <name>` is no lookup by name: tmux reads `$x`, `@x`
    /// and `%x` as ids and a `;` at the end as the end of the command, and it takes `pl` for a
    /// session called `plain`.
    pub fn session_id(name: &str) -> Result<Option<String>> {
        let out = Self::run(&["list-sessions", "-F", "#{session_id} #{session_name}"])?;
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|line| line.split_once(' '))
            .find(|(_, found)| *found == name)
            .map(|(id, _)| id.to_string()))
    }

    /// The `-t` value for a session that must be there.
    pub fn session_target(name: &str) -> Result<String> {
        Self::session_id(name)?
            .ok_or_else(|| PodError::Other(anyhow::anyhow!("tmux has no session named '{name}'")))
    }

    /// List a session's panes for recovery — **socket-aware and exit-status validated**, because it
    /// routes through [`Tmux::run`] (which prepends `-L <socket>` and returns `Err` on a non-zero
    /// tmux exit). An earlier version shelled out to `tmux` directly: it ignored
    /// `FORGE_POD_TMUX_SOCKET` (hitting the operator's real server) and swallowed the exit status, so
    /// a failed enumeration looked like "no dead panes".
    /// Format: `pane_dead|pane_index|pane_id|window_id|session_id|mark|window`. The name is free text, so
    /// it comes last. The mark is that of [`PANE_MARK`], empty on a pane that forge did not make.
    pub fn list_panes_for(session: &str) -> Result<String> {
        let out = Self::run(&[
            "list-panes",
            "-t",
            &Self::session_target(session)?,
            "-s",
            "-F",
            "#{pane_dead}|#{pane_index}|#{pane_id}|#{window_id}|#{session_id}|#{@forge_pane}|#{window_name}",
        ])?;
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// The folder tmux started a pane in, `None` when this tmux does not say (3.2a does not).
    pub fn pane_start_path(pane_id: &str) -> Result<Option<String>> {
        let out = Self::run(&["display-message", "-p", "-t", pane_id, "#{pane_start_path}"])?;
        let path = String::from_utf8_lossy(&out.stdout);
        let path = path.strip_suffix('\n').unwrap_or(&path);
        Ok((!path.is_empty()).then(|| path.to_string()))
    }

    pub fn session_exists(name: &str) -> bool {
        matches!(Self::session_id(name), Ok(Some(_)))
    }

    /// Tri-state session existence — the recovery guard must distinguish "server up, session gone"
    /// (benign) from "cannot reach the server" (an error to surface). `session_exists` collapses
    /// BOTH to `false`, so a dead/unreachable server there reads as benign absence and a recovery
    /// silently no-ops (regate round-2 A).
    pub fn session_existence(name: &str) -> Existence {
        match Self::session_id(name) {
            Ok(Some(_)) => Existence::Present,
            Ok(None) => Existence::ConfirmedAbsent,
            Err(e) => Existence::Error(e.to_string()),
        }
    }

    pub fn list_sessions() -> Result<Vec<String>> {
        let out = tmux_command()
            .args(["list-sessions", "-F", "#{session_name}"])
            .output()?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            // No server running is not an error — it means no sessions. Anything else is one: an
            // empty list would read as "nothing to do".
            if stderr.contains("no server running") || stderr.contains("No such file or directory")
            {
                return Ok(Vec::new());
            }
            return Err(PodError::TmuxFailed {
                cmd: "tmux list-sessions".into(),
                code: out.status.code().unwrap_or(-1),
                stderr: stderr.into_owned(),
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(String::from)
            .collect())
    }

    pub fn kill_session(name: &str) -> Result<()> {
        if let Ok(Some(id)) = Self::session_id(name) {
            Self::run(&["kill-session", "-t", &id])?;
        }
        Ok(())
    }
}

impl Tmux {
    /// The windows of a session with their number of panes, in order.
    pub fn windows(session: &str) -> Result<Vec<(String, usize)>> {
        let out = Self::run(&[
            "list-windows",
            "-t",
            &Self::session_target(session)?,
            "-F",
            "#{window_panes} #{window_name}",
        ])?;
        let out = String::from_utf8_lossy(&out.stdout);
        let windows = out.lines().filter_map(|line| line.split_once(' '));
        Ok(windows
            .filter_map(|(panes, name)| Some((name.to_string(), panes.parse().ok()?)))
            .collect())
    }
}

/// One tmux invocation, as arguments. The unit of the pure spawn plan.
pub type TmuxArgs = Vec<String>;

/// Compute the full tmux argument sequence for spawning a pod — **pure, no execution**.
///
/// This is the seam that makes spawn behaviour testable against the live pod shapes without a
/// tmux server: the plan for a given `PodConfig` is deterministic, so parity can be asserted on
/// the argument sequence rather than on observed side effects.
pub fn spawn_plan(pod: &PodConfig) -> Result<Vec<TmuxArgs>> {
    let mut plan: Vec<TmuxArgs> = Vec::new();
    let pod_root = pod.expanded_root();

    let first_window = pod
        .windows
        .first()
        .ok_or_else(|| PodError::InvalidConfig("no windows".into()))?;
    let first_pane = first_window
        .panes
        .first()
        .ok_or_else(|| PodError::InvalidConfig("no panes in first window".into()))?;

    let first_cwd = pane_dir(first_pane, pod_root.as_deref());
    plan.push(owned(&[
        "new-session",
        "-d",
        "-s",
        &pod.name,
        "-n",
        &first_window.name,
        "-c",
        &first_cwd.display().to_string(),
    ]));

    let win_target = format!("{}:{}", pod.name, first_window.name);
    if let Some(cmd) = first_pane.command.as_deref().filter(|c| !c.is_empty()) {
        plan.push(owned(&["send-keys", "-t", &win_target, cmd, "Enter"]));
    }

    for pane in first_window.panes.iter().skip(1) {
        let pane_cwd = pane_dir(pane, pod_root.as_deref());
        plan.push(owned(&[
            "split-window",
            "-t",
            &win_target,
            "-c",
            &pane_cwd.display().to_string(),
        ]));
        if let Some(cmd) = pane.command.as_deref().filter(|c| !c.is_empty()) {
            plan.push(owned(&["send-keys", "-t", &win_target, cmd, "Enter"]));
        }
    }

    if first_window.panes.len() > 1 {
        plan.push(owned(&[
            "select-layout",
            "-t",
            &win_target,
            &first_window.layout,
        ]));
    }

    for window in pod.windows.iter().skip(1) {
        plan.extend(window_plan(pod, window, pod_root.as_deref())?);
    }

    Ok(plan)
}

fn window_plan(pod: &PodConfig, window: &Window, pod_root: Option<&Path>) -> Result<Vec<TmuxArgs>> {
    let mut plan = Vec::new();
    let first_pane = window
        .panes
        .first()
        .ok_or_else(|| PodError::InvalidConfig(format!("window '{}' has no panes", window.name)))?;
    let first_cwd = pane_dir(first_pane, pod_root);
    let target_session = format!("{}:", pod.name);

    plan.push(owned(&[
        "new-window",
        "-t",
        &target_session,
        "-n",
        &window.name,
        "-c",
        &first_cwd.display().to_string(),
    ]));

    let win_target = format!("{}:{}", pod.name, window.name);
    if let Some(cmd) = first_pane.command.as_deref().filter(|c| !c.is_empty()) {
        plan.push(owned(&["send-keys", "-t", &win_target, cmd, "Enter"]));
    }

    for pane in window.panes.iter().skip(1) {
        let pane_cwd = pane_dir(pane, pod_root);
        plan.push(owned(&[
            "split-window",
            "-t",
            &win_target,
            "-c",
            &pane_cwd.display().to_string(),
        ]));
        if let Some(cmd) = pane.command.as_deref().filter(|c| !c.is_empty()) {
            plan.push(owned(&["send-keys", "-t", &win_target, cmd, "Enter"]));
        }
    }

    if window.panes.len() > 1 {
        plan.push(owned(&["select-layout", "-t", &win_target, &window.layout]));
    }

    Ok(plan)
}

fn owned(args: &[&str]) -> TmuxArgs {
    args.iter().map(|s| s.to_string()).collect()
}

pub struct PodSpawner<'a> {
    pub pod: &'a PodConfig,
    pub force: bool,
}

impl<'a> PodSpawner<'a> {
    pub fn new(pod: &'a PodConfig, force: bool) -> Self {
        Self { pod, force }
    }

    pub fn spawn(&self) -> Result<()> {
        Tmux::ensure_installed()?;

        if Tmux::session_exists(&self.pod.name) {
            if self.force {
                tracing::warn!("session '{}' exists — killing (force)", self.pod.name);
                Tmux::kill_session(&self.pod.name)?;
            } else {
                return Err(PodError::SessionExists(self.pod.name.clone()));
            }
        }

        for args in spawn_plan(self.pod)? {
            let borrowed: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
            Tmux::run(&borrowed)?;
        }

        self.install_session_hooks()?;
        Ok(())
    }

    /// Mark the panes, and install the `pane-died` / `client-detached` hooks, on a pod **forge itself
    /// spawned**.
    ///
    /// This is not the "hook-rebind" work: rebinding means re-pointing *existing live cosmux sessions* at
    /// forge, see [`super::adopt`]. Installing hooks on a session this process just created is ordinary
    /// `start` behaviour.
    fn install_session_hooks(&self) -> Result<()> {
        let session = &self.pod.name;
        if !self.pod.on_pane_dead.is_empty()
            && let Err(e) = self.keep_dead_panes()
        {
            eprintln!("forge: pod '{session}' keeps no dead panes, so none is recovered: {e}");
        }
        install_hooks(self.pod);
        Ok(())
    }

    /// Keep the dead panes of the pod around, so the hook can observe them, and mark each with its place
    /// in the file. Only those: a pane that the user opens beside them closes as usual.
    fn keep_dead_panes(&self) -> Result<()> {
        let session = Tmux::session_target(&self.pod.name)?;
        let windows = Tmux::window_ids(&self.pod.name)?;
        for (at, (id, window)) in windows.iter().zip(&self.pod.windows).enumerate() {
            let panes = Tmux::run(&["list-panes", "-t", id, "-F", "#{pane_id}"])?;
            let panes = String::from_utf8_lossy(&panes.stdout).into_owned();
            let panes: Vec<&str> = panes.lines().collect();
            for (pane, tmux_id) in panes.iter().enumerate() {
                // One has ended already, so which one is which is not sure any more.
                let mark = format!("{at}.{pane}.{session}");
                let marked = windows.len() == self.pod.windows.len()
                    && panes.len() == window.panes.len()
                    && Tmux::run(&["set-option", "-p", "-t", tmux_id, PANE_MARK, &mark]).is_ok();
                // Older tmux versions have no options for one pane.
                let scope = if marked { "-p" } else { "-w" };
                Tmux::run(&["set-option", scope, "-t", tmux_id, "remain-on-exit", "on"])?;
            }
        }
        Ok(())
    }
}

/// Set the hooks of a pod that it does not have yet. For `pane-died` that is one in every window.
///
/// The pod runs without its hooks (older tmux versions may not know them), so a failure does not stop it.
/// But the user has to know that recovery will not.
fn install_hooks(pod: &PodConfig) {
    let (session, exe) = (&pod.name, current_exe());
    let set = |kind: SessionHook| -> Result<()> {
        let hook = forge_hook(&exe, kind, session);
        for place in Tmux::hook_places(session, kind)? {
            Tmux::put_hook(&place, kind, &hook)?;
        }
        Ok(())
    };
    let wanted = [
        (SessionHook::PaneDied, &pod.on_pane_dead),
        (SessionHook::ClientDetached, &pod.after_detach),
    ];
    for (kind, _) in wanted.into_iter().filter(|(_, run)| !run.is_empty()) {
        if let Err(e) = set(kind) {
            eprintln!(
                "forge: pod '{session}' runs without its {} hook: {e}",
                kind.tmux_name()
            );
        }
    }
}

/// A pod that a forge up to v1.10.0 started has its hook in one window only. The others get it, and keep
/// their dead panes.
pub fn complete_hooks(pod: &PodConfig) -> Result<()> {
    if !pod.on_pane_dead.is_empty() {
        for id in &Tmux::window_ids(&pod.name)? {
            Tmux::run(&["set-option", "-w", "-t", id, "remain-on-exit", "on"])?;
        }
    }
    install_hooks(pod);
    Ok(())
}

/// The forge binary path, used verbatim inside the hooks it installs. Falls back to the bare name
/// so a hook is still meaningful if the exe path cannot be read.
pub fn current_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("forge"))
}

/// Which tmux session hook a value belongs to. The two forge drives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionHook {
    PaneDied,
    ClientDetached,
}

impl SessionHook {
    /// The tmux option name.
    pub fn tmux_name(self) -> &'static str {
        match self {
            Self::PaneDied => "pane-died",
            Self::ClientDetached => "client-detached",
        }
    }

    /// The forge subcommand the hook invokes.
    fn subcommand(self) -> &'static str {
        match self {
            Self::PaneDied => "_pane-recover",
            Self::ClientDetached => "_after-detach",
        }
    }

    pub const ALL: [SessionHook; 2] = [SessionHook::PaneDied, SessionHook::ClientDetached];
}

/// Build the forge form of a session hook — `<exe> pod _pane-recover <session>`.
///
/// The `pod ` infix is the exact discriminator [`crate::pod::adopt::classify_hook`] keys on: cosmux
/// invokes `<exe> _pane-recover`, forge invokes `<exe> pod _pane-recover`, so ownership is readable
/// straight off the hook string with no separate marker.
///
/// A session name is free text: it is quoted as an argument, and only its plain characters go into
/// the name of the log file.
pub fn forge_hook(exe: &Path, kind: SessionHook, session: &str) -> String {
    format!(
        "run-shell '{} pod {} {} >> {} 2>&1'",
        hook_word(&exe.to_string_lossy()),
        kind.subcommand(),
        hook_word(session),
        hook_log(session),
    )
}

/// The log file that a forge hook of this session writes. It stands in the hook as it is, however tmux
/// quotes the rest, and stays there when the session gets another name.
pub fn hook_log(session: &str) -> String {
    let name = session.replace(|c| !is_plain(c), "_");
    format!("/tmp/forge-pod-{name}.log")
}

/// Letters, digits, `-` and `_`: no meaning to tmux, to a shell or in a path.
fn is_plain(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_')
}

/// `text` as one word of the shell command inside `run-shell '…'`.
///
/// Two readers come before the program: tmux ends its string at `'` and expands `#`, and the shell
/// expands `"`, `\`, `$` and `` ` `` inside the double quotes used here.
fn hook_word(text: &str) -> String {
    if !text.is_empty() && text.chars().all(|c| is_plain(c) || matches!(c, '/' | '.')) {
        return text.to_string();
    }
    let mut word = String::from("\"");
    for c in text.chars() {
        match c {
            '\'' => word.push_str(r#"'"'"'"#),
            // `##` is a plain `#`, except before `[`, where tmux keeps both: so end the quotes there.
            '#' => word.push_str("##\"\""),
            '"' | '\\' | '$' | '`' => word.extend(['\\', c]),
            _ => word.push(c),
        }
    }
    word.push('"');
    word
}

/// One hook as tmux shows it: in which window or session, at which number, and what it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hook {
    /// The tmux id: `@3` for `pane-died`, `$1` for `client-detached`.
    pub place: String,
    pub index: u32,
    pub runs: String,
}

/// What `show-options` prints for one hook: a line `pane-died[0] <value>` for each. A hook that is not set
/// prints nothing, or its name alone.
fn hook_lines(place: &str, name: &str, shown: &str) -> Vec<Hook> {
    let line = |line: &str| {
        let (index, runs) = line
            .strip_prefix(name)?
            .strip_prefix('[')?
            .split_once("] ")?;
        Some(Hook {
            place: place.to_string(),
            index: index.parse().ok()?,
            runs: runs.trim_end().to_string(),
        })
    };
    shown.lines().filter_map(line).collect()
}

impl Tmux {
    /// The tmux ids of the windows of a session, in order.
    pub fn window_ids(session: &str) -> Result<Vec<String>> {
        let session = Self::session_target(session)?;
        let out = Self::run(&["list-windows", "-t", &session, "-F", "#{window_id}"])?;
        let ids = String::from_utf8_lossy(&out.stdout);
        Ok(ids.lines().map(String::from).collect())
    }

    /// Where tmux keeps this hook: in each window, or in the session. A session as the target of a hook
    /// that belongs to a window means only the window in front.
    pub fn hook_places(session: &str, kind: SessionHook) -> Result<Vec<String>> {
        Ok(match kind {
            SessionHook::PaneDied => Self::window_ids(session)?,
            SessionHook::ClientDetached => vec![Self::session_target(session)?],
        })
    }

    /// The hooks of this kind in one window or session. One that is not there, or a tmux that cannot
    /// answer, is an error: read as "unset", the hook would be skipped silently.
    pub fn hooks_at(place: &str, kind: SessionHook) -> Result<Vec<Hook>> {
        match Self::run(&["show-options", "-t", place, kind.tmux_name()]) {
            Ok(out) => {
                let shown = String::from_utf8_lossy(&out.stdout);
                Ok(hook_lines(place, kind.tmux_name(), &shown))
            }
            // What some versions say for a hook that is not set.
            Err(PodError::TmuxFailed { stderr, .. })
                if stderr.contains("invalid option") || stderr.contains("unknown option") =>
            {
                Ok(Vec::new())
            }
            Err(e) => Err(e),
        }
    }

    /// The hooks of this kind in all windows of a session.
    pub fn hooks(session: &str, kind: SessionHook) -> Result<Vec<Hook>> {
        let mut all = Vec::new();
        for place in Self::hook_places(session, kind)? {
            match Self::hooks_at(&place, kind) {
                Ok(hooks) => all.extend(hooks),
                // The window was closed in this moment.
                Err(e) if Self::hook_places(session, kind)?.contains(&place) => return Err(e),
                Err(_) => {}
            }
        }
        Ok(all)
    }

    /// Put another value in the place of this hook, passed as one argument (no shell reads it again). Other
    /// hooks at the same window stay.
    pub fn replace_hook(hook: &Hook, kind: SessionHook, value: &str) -> Result<()> {
        let line = format!("{}[{}]", kind.tmux_name(), hook.index);
        Self::run(&["set-hook", "-t", &hook.place, &line, value])?;
        Ok(())
    }

    pub fn remove_hook(hook: &Hook, kind: SessionHook) -> Result<()> {
        let line = format!("{}[{}]", kind.tmux_name(), hook.index);
        Self::run(&["set-hook", "-u", "-t", &hook.place, &line])?;
        Ok(())
    }

    /// Forge's own hook for this window or session: in the place of an older one of forge, else beside those
    /// that are there.
    pub fn put_hook(place: &str, kind: SessionHook, value: &str) -> Result<()> {
        let there = Self::hooks_at(place, kind)?;
        let ours = |hook: &&Hook| classify_hook(Some(&hook.runs)) == HookOwner::Forge;
        match there.iter().find(ours) {
            Some(hook) => Self::replace_hook(hook, kind, value),
            None => Self::add_hook(place, kind, value),
        }
    }

    /// Add a hook beside those that are there.
    pub fn add_hook(place: &str, kind: SessionHook, value: &str) -> Result<()> {
        Self::run(&["set-hook", "-a", "-t", place, kind.tmux_name(), value])?;
        Ok(())
    }

    /// The ids of all windows and sessions of this tmux.
    pub fn all_places() -> Result<Vec<String>> {
        let out = Self::run(&["list-windows", "-a", "-F", "#{window_id} #{session_id}"])?;
        let ids = String::from_utf8_lossy(&out.stdout);
        Ok(ids.split_whitespace().map(String::from).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pod(yaml: &str) -> PodConfig {
        PodConfig::parse(yaml, "test").expect("valid pod")
    }

    #[test]
    fn only_a_server_that_does_not_run_has_no_sessions() {
        for (said, socket) in [
            (
                "no server running on /tmp/tmux-1/default\n",
                Some("/tmp/tmux-1/default"),
            ),
            (
                "error connecting to /tmp/my dir/x (No such file or directory)\n",
                Some("/tmp/my dir/x"),
            ),
            ("error connecting to /tmp/x (Permission denied)\n", None),
            ("server exited unexpectedly\n", None),
            ("", None),
        ] {
            let asked = no_server(said);
            assert_eq!(asked.and_then(|a| a.socket).as_deref(), socket, "{said}");
        }
    }

    #[test]
    fn single_pane_plan_has_no_split_or_layout() {
        let plan = spawn_plan(&pod(
            "name: p\nwindows:\n  - name: main\n    panes:\n      - cwd: /tmp\n        command: htop\n",
        ))
        .unwrap();
        assert_eq!(plan[0][0], "new-session");
        assert!(plan[0].contains(&"/tmp".to_string()));
        assert_eq!(plan[1][0], "send-keys");
        assert!(
            !plan.iter().any(|a| a[0] == "select-layout"),
            "a single pane needs no layout: {plan:?}"
        );
        assert!(!plan.iter().any(|a| a[0] == "split-window"));
    }

    #[test]
    fn multi_pane_window_splits_then_applies_layout() {
        let plan = spawn_plan(&pod(
            "name: p\nwindows:\n  - name: main\n    layout: even-horizontal\n    panes:\n      - command: a\n      - command: b\n",
        ))
        .unwrap();
        let kinds: Vec<&str> = plan.iter().map(|a| a[0].as_str()).collect();
        assert_eq!(
            kinds,
            vec![
                "new-session",
                "send-keys",
                "split-window",
                "send-keys",
                "select-layout"
            ]
        );
        assert!(
            plan.last()
                .unwrap()
                .contains(&"even-horizontal".to_string())
        );
    }

    #[test]
    fn additional_windows_use_new_window_not_new_session() {
        let plan = spawn_plan(&pod(
            "name: p\nwindows:\n  - name: one\n    panes:\n      - command: a\n  - name: two\n    panes:\n      - command: b\n",
        ))
        .unwrap();
        assert_eq!(
            plan.iter().filter(|a| a[0] == "new-session").count(),
            1,
            "exactly one session is created"
        );
        let new_window = plan
            .iter()
            .find(|a| a[0] == "new-window")
            .expect("window 2");
        assert!(new_window.contains(&"two".to_string()));
    }

    #[test]
    fn pane_cwd_wins_over_pod_root_and_root_fills_the_gap() {
        let plan = spawn_plan(&pod(
            "name: p\nroot: /pod/root\nwindows:\n  - name: w\n    panes:\n      - cwd: /explicit\n        command: a\n      - command: b\n",
        ))
        .unwrap();
        assert!(
            plan[0].contains(&"/explicit".to_string()),
            "explicit pane cwd wins: {:?}",
            plan[0]
        );
        let split = plan.iter().find(|a| a[0] == "split-window").unwrap();
        assert!(
            split.contains(&"/pod/root".to_string()),
            "pane without cwd falls back to pod root: {split:?}"
        );
    }

    #[test]
    fn empty_command_produces_no_send_keys() {
        let plan = spawn_plan(&pod(
            "name: p\nwindows:\n  - name: w\n    panes:\n      - command: ''\n",
        ))
        .unwrap();
        assert!(
            !plan.iter().any(|a| a[0] == "send-keys"),
            "an empty command must not be typed into the pane: {plan:?}"
        );
    }

    #[test]
    fn socket_env_is_read_at_invocation_time() {
        // Proves the seam exists and is off by default — production must use the default server.
        let previous = std::env::var_os(TMUX_SOCKET_ENV);
        unsafe { std::env::remove_var(TMUX_SOCKET_ENV) };
        let plain = format!("{:?}", tmux_command());
        unsafe { std::env::set_var(TMUX_SOCKET_ENV, "forge-test-socket") };
        let redirected = format!("{:?}", tmux_command());
        match previous {
            Some(v) => unsafe { std::env::set_var(TMUX_SOCKET_ENV, v) },
            None => unsafe { std::env::remove_var(TMUX_SOCKET_ENV) },
        }
        assert!(
            !plain.contains("-L"),
            "default server in production: {plain}"
        );
        assert!(
            redirected.contains("forge-test-socket"),
            "tests must reach a private server: {redirected}"
        );
    }

    #[test]
    fn a_plain_session_keeps_the_hook_it_always_had() {
        assert_eq!(
            forge_hook(Path::new("/opt/forge"), SessionHook::PaneDied, "my-pod_1"),
            "run-shell '/opt/forge pod _pane-recover my-pod_1 >> /tmp/forge-pod-my-pod_1.log 2>&1'"
        );
    }

    #[test]
    fn the_log_name_holds_only_plain_characters() {
        for session in ["../../home/x/file", "a b", "a;b", "a'b", "$(id)", "x\ny"] {
            let hook = forge_hook(Path::new("/opt/forge"), SessionHook::PaneDied, session);
            let log = hook.rsplit_once(" >> /tmp/forge-pod-").unwrap().1;
            let name = log.strip_suffix(".log 2>&1'").unwrap();
            assert!(name.chars().all(is_plain), "{session:?}: {name}");
        }
    }

    #[test]
    fn a_session_name_is_quoted_for_tmux_and_the_shell() {
        for (session, word) in [
            ("a b", r#""a b""#),
            ("it's", r#""it'"'"'s""#),
            ("$(x)`y`", r#""\$(x)\`y\`""#),
            ("#[x]", "\"##\"\"[x]\""),
            (r#"q"\"#, r#""q\"\\""#),
            ("", r#""""#),
        ] {
            let hook = forge_hook(
                Path::new("/opt/forge"),
                SessionHook::ClientDetached,
                session,
            );
            let start = format!("run-shell '/opt/forge pod _after-detach {word} >> /tmp/");
            assert!(hook.starts_with(&start), "{session:?}: {hook}");
        }
    }

    /// tmux and the shell both read the hook, so the check runs both: the program gets the session
    /// name as it is, as one argument, and nothing else runs.
    #[cfg(unix)]
    #[test]
    fn a_session_name_reaches_the_program_as_one_argument() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let tmux = |args: &[&str]| {
            Command::new("tmux")
                .args([
                    "-S",
                    dir.path().join("s").to_str().unwrap(),
                    "-f",
                    "/dev/null",
                ])
                .args(args)
                .output()
        };
        if !tmux(&["new-session", "-d", "-s", "t", "sleep 60"]).is_ok_and(|o| o.status.success()) {
            eprintln!("tmux not available: skipped");
            return;
        }
        // A space in the program path, too.
        let exe = dir.path().join("a program");
        let marker = dir.path().join("ran");
        std::fs::write(
            &exe,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$#\" \"$@\" > '{}/got'\n",
                dir.path().display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();

        let run = format!("touch {}", marker.display());
        let names = [
            "plain".to_string(),
            "Release Notes".to_string(),
            "it's".to_string(),
            format!("x; {run}; y"),
            format!("x'; run-shell '{run}"),
            format!("$({run})`{run}`"),
            format!("#({run})#{{session_name}}"),
            "#[fg=red]a#[x]##".to_string(),
            r#"q"u\o"#.to_string(),
        ];
        for session in &names {
            let hook = forge_hook(&exe, SessionHook::PaneDied, session);
            let out = tmux(&["if-shell", "-F", "1", &hook]).unwrap();
            assert!(out.status.success(), "{session:?}: {out:?}");
            let got = dir.path().join("got");
            let start = std::time::Instant::now();
            let want = format!("3\npod\n_pane-recover\n{session}\n");
            while std::fs::read_to_string(&got).unwrap_or_default() != want
                && start.elapsed().as_secs() < 10
            {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert_eq!(std::fs::read_to_string(&got).unwrap_or_default(), want);
            std::fs::remove_file(&got).unwrap();

            // tmux prints the hook in its own quoting, and adoption still knows it as forge's.
            tmux(&["set-hook", "-t", "t", "pane-died", &hook]).unwrap();
            let shown = tmux(&["show-options", "-t", "t", "pane-died"])
                .unwrap()
                .stdout;
            assert_eq!(
                crate::pod::adopt::classify_hook(Some(&String::from_utf8_lossy(&shown))),
                crate::pod::adopt::HookOwner::Forge,
                "{session:?}"
            );
        }
        assert!(!marker.exists(), "part of a session name ran as a command");
        tmux(&["kill-server"]).ok();
    }
}
