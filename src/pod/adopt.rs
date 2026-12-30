//! Adoption state machine — consolidation RFC §1.5.
//!
//! This drives the migration from cosmux to forge as the pod-store's production writer. It is built
//! **on top of** [`super::journal`], which is the sole authority signal: nothing here grants a write
//! by itself; every path funnels authority through the journal's terminal `adopted` state.
//!
//! # Deterministic adopt order (§1.5)
//!
//! 1. **Preflight** — refuse unless zero cosmux processes and zero mid-respawn panes; then write
//!    `adopting` **before any surface is touched**, so authority refuses from the first instant.
//! 2. **Shim** — install a `cosmux` → `forge pod` shim, so any lingering `cosmux` CLI invocation
//!    reaches forge (which refuses production writes until terminal). From here there are zero CLI
//!    writers: a brief write-freeze, never a dual-writer. A program or link that stands there is
//!    moved aside to `cosmux.before-forge`.
//! 3. **Hook rebind** — enumerate every live session, rewrite cosmux-exe hooks → forge, verify the
//!    readback per session. A pane-died hook firing mid-rebind that reaches forge's `_pane-recover`
//!    appends a durable recovery intent rather than acting (it has no authority yet).
//! 4. **Recovery drain** — execute every pending recovery, flip to `complete` after the respawn.
//! 5. **Terminal commit** — the FINAL write; production authority enables only now.
//!
//! # Rollback
//!
//! `unadopt` (and `--abort`, `--repair`) mirror the machine in reverse: restore every hook from the
//! backup captured at rebind, remove the shim (and put back what stood there), remove the journal. All three are also reachable from
//! the **standalone shell script**, which takes the same `flock` and so blocks against a live locked
//! operation instead of racing it — the script is why rollback never depends on the forge binary.
//!
//! # Test isolation
//!
//! Every destructive surface has an env seam that defaults to its live location, so production is
//! unchanged, and a `cfg(test)` guard that **panics** on a write outside the temp dir: the shim path
//! ([`SHIM_PATH_ENV`]), the tmux socket (`FORGE_POD_TMUX_SOCKET`), and the journal
//! (`FORGE_POD_JOURNAL_DIR`). Failure injection ([`FAIL_AT_ENV`]) is reachable **only** when the
//! journal dir is redirected, so it can never fire against the live journal.

use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use super::config::expand_path;
use super::error::{PodError, Result};
use super::journal::{self, Authority, CommitOutcome, StepState, TransitionState};
use super::tmux::{Asked, Hook, SessionHook, Tmux, current_exe, forge_hook, hook_log};
use crate::core::whole_file::{write_atomic, write_unless_changed};

/// Redirects the installed shim path. Test isolation only — unset in production.
pub const SHIM_PATH_ENV: &str = "FORGE_POD_SHIM_PATH";

/// Injects a simulated crash at a named point relative to a durable journal write. Reachable only
/// when `FORGE_POD_JOURNAL_DIR` is also set, so it is unreachable against the live journal.
pub const FAIL_AT_ENV: &str = "FORGE_POD_ADOPT_FAIL_AT";

/// Sentinel written in the hook-backup file when the original hook was unset — restore = `-u`.
const UNSET_SENTINEL: &str = "\u{0}UNSET";

// ---------------------------------------------------------------------------------------------
// Hook ownership — pure classification
// ---------------------------------------------------------------------------------------------

/// Who a live session hook currently points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookOwner {
    /// No hook set.
    Absent,
    /// cosmux — invokes `<exe> _pane-recover` (no `pod` infix).
    Cosmux,
    /// forge — invokes `<exe> pod _pane-recover`.
    Forge,
    /// Something else entirely. Never touched: forge only rebinds cosmux's own hooks.
    Foreign,
}

/// Classify a hook value — **pure**. The discriminator is the `pod ` infix that forge's hook has
/// and cosmux's does not, matching [`forge_hook`] exactly. Both binaries invoke the same recovery
/// subcommands, so the presence of `_pane-recover`/`_after-detach` marks it as one of the two.
pub fn classify_hook(value: Option<&str>) -> HookOwner {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return HookOwner::Absent;
    };
    let is_recovery = value.contains("_pane-recover") || value.contains("_after-detach");
    if !is_recovery {
        return HookOwner::Foreign;
    }
    if value.contains(" pod _pane-recover") || value.contains(" pod _after-detach") {
        HookOwner::Forge
    } else {
        HookOwner::Cosmux
    }
}

// ---------------------------------------------------------------------------------------------
// Preflight — pure decision
// ---------------------------------------------------------------------------------------------

/// The adopt gate: refuse while a second writer could still act (§1.5 step 1). Pure so both refusal
/// reasons are tested without spawning processes.
pub fn adopt_preflight(cosmux_running: bool, mid_respawn_panes: bool) -> Result<()> {
    if cosmux_running {
        return Err(PodError::Other(anyhow::anyhow!(
            "refusing to adopt while a `cosmux` process is running — it could write the store \
             concurrently. Stop cosmux, then re-run `forge pod adopt`."
        )));
    }
    if mid_respawn_panes {
        return Err(PodError::Other(anyhow::anyhow!(
            "refusing to adopt while a pane is mid-respawn — its recovery could write the store. \
             Let it settle, then re-run `forge pod adopt`."
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Failure injection — reachable only against a redirected journal
// ---------------------------------------------------------------------------------------------

fn injection_enabled() -> bool {
    std::env::var_os(journal::JOURNAL_DIR_ENV).is_some_and(|v| !v.is_empty())
}

/// Simulate a crash at `marker` if `FORGE_POD_ADOPT_FAIL_AT` names it. Modelled as an error rather
/// than a real `exit`, so the harness can drive resume/repair; only durable disk state matters, and
/// the marker fires at an exact point relative to a journal write, exactly as a crash there would.
fn crash_if(marker: &str) -> Result<()> {
    if !injection_enabled() {
        return Ok(());
    }
    let at = std::env::var(FAIL_AT_ENV).unwrap_or_default();
    // `<marker>:wait` stops there until the file `go` lies beside the journal.
    if at.strip_suffix(":wait") == Some(marker) {
        std::fs::write(journal::journal_dir().join("waits"), "")?;
        while !journal::journal_dir().join("go").exists() {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    if at == marker {
        return Err(PodError::Other(anyhow::anyhow!(
            "injected crash at {marker}"
        )));
    }
    Ok(())
}

/// True if the caller injected this exact crash — lets the orchestrator distinguish a modelled
/// crash (leave disk as-is, stop) from a genuine error (surface it).
fn is_injected(error: &PodError) -> bool {
    error.to_string().contains("injected crash at")
}

// ---------------------------------------------------------------------------------------------
// Shim — the `cosmux` → `forge pod` redirect
// ---------------------------------------------------------------------------------------------

pub fn shim_path() -> PathBuf {
    match std::env::var_os(SHIM_PATH_ENV) {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => expand_path("~/.local/bin/cosmux"),
    }
}

fn shim_contents(exe: &Path) -> String {
    format!(
        "#!/usr/bin/env bash\n\
         {SHIM_MARK} — installed by `forge pod adopt` (consolidation RFC §1.5).\n\
         # Redirects `cosmux <args>` to `forge pod <args>` so exactly one binary writes the store.\n\
         # Removed by `forge pod unadopt` / the standalone rollback script.\n\
         exec '{}' pod \"$@\"\n",
        exe.display()
    )
}

#[cfg(test)]
fn assert_shim_write_allowed(path: &Path) {
    let temp = std::env::temp_dir();
    assert!(
        path.starts_with(&temp),
        "REFUSING to install the shim outside the temp dir during tests: {}\n\
         Set {SHIM_PATH_ENV} to a temp path in this test.",
        path.display()
    );
}

#[cfg(not(test))]
fn assert_shim_write_allowed(_path: &Path) {}

/// The words that make a file our shim, for this binary and for the standalone script.
const SHIM_MARK: &str = "# forge pod adoption shim";

/// What stands at the place of the shim. Only our own is ever written over or removed.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum AtShim {
    Nothing,
    Ours,
    /// A link to our shim: up to v1.9.1 it was written through a link of the user's.
    LinkToOurs,
    /// A program, a link or a folder that forge did not make, such as cosmux itself.
    Other,
    /// A file that this user cannot read, so it can be either.
    Unreadable,
}

fn at_shim() -> Result<AtShim> {
    at(&shim_path())
}

pub(super) fn at(path: &Path) -> Result<AtShim> {
    let link = match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(AtShim::Nothing),
        Err(e) => return Err(e.into()),
        Ok(meta) => meta.is_symlink(),
    };
    if !std::fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
        return Ok(AtShim::Other);
    }
    // The script is short, and a program can be large.
    let mut start = Vec::new();
    match std::fs::File::open(path) {
        Ok(file) => file.take(4096).read_to_end(&mut start)?,
        Err(e) if e.kind() == ErrorKind::PermissionDenied && !link => {
            return Ok(AtShim::Unreadable);
        }
        Err(e) if e.kind() == ErrorKind::PermissionDenied => return Ok(AtShim::Other),
        Err(e) => return Err(e.into()),
    };
    let second = start.split(|b| *b == b'\n').nth(1);
    let ours = second.is_some_and(|line| line.starts_with(SHIM_MARK.as_bytes()));
    Ok(match (ours, link) {
        (true, false) => AtShim::Ours,
        (true, true) => AtShim::LinkToOurs,
        (false, _) => AtShim::Other,
    })
}

/// After an adoption every call of cosmux goes to forge, so forge is the only one that writes the store.
/// When another program stands in place of our script, cosmux itself installed anew, both would write it.
/// It cannot know that; so forge leaves the store to it, and says how to go on.
pub(super) fn only_writer() -> Result<()> {
    let at = at_shim()?;
    if !matches!(at, AtShim::Other | AtShim::Unreadable) {
        return Ok(());
    }
    let (path, kept) = (shim_path(), kept_path());
    let first = match at {
        AtShim::Unreadable => format!("make {} readable, or move it away. Then ", path.display()),
        _ => String::new(),
    };
    let between = match is_there(&kept) {
        true => format!(", move {} away,", kept.display()),
        false => String::new(),
    };
    Err(PodError::Other(anyhow::anyhow!(
        "nothing was changed: {} is not forge's script any more, so another program can write {} too.\n\
         To go on with that program: {first}`forge pod unadopt`. It stays where it is.\n\
         To go on with forge: {first}`forge pod unadopt`{between} and `forge pod adopt`. The program waits \
         beside it then.",
        path.display(),
        super::state::state_path().display()
    )))
}

/// Where the program that was there waits until `unadopt` puts it back.
fn kept_path() -> PathBuf {
    let mut kept = shim_path().into_os_string();
    kept.push(".before-forge");
    PathBuf::from(kept)
}

/// Is there while this adoption has put something aside. Without it, a file at [`kept_path`] is left
/// from an earlier one and none of this one's business.
fn kept_record_path() -> PathBuf {
    journal::journal_dir().join("pod-adoption.kept")
}

fn is_there(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn remove_if_there(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Removes our own shim, or an old link to it.
fn remove_ours(at: &AtShim) -> Result<()> {
    let path = shim_path();
    if *at == AtShim::LinkToOurs {
        println!(
            "! {} was a link to {}. An older forge wrote its script into that file; the link goes, the \
             file stays.",
            path.display(),
            path.canonicalize()?.display()
        );
    }
    remove_if_there(&path)
}

/// Runs under the lock of the journal, like [`remove_shim`]: the two never meet halfway.
fn install_shim(exe: &Path) -> Result<()> {
    let path = shim_path();
    assert_shim_write_allowed(&path);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    match at_shim()? {
        AtShim::Nothing => {}
        at @ (AtShim::Ours | AtShim::LinkToOurs) => remove_ours(&at)?,
        AtShim::Other | AtShim::Unreadable => {
            let kept = kept_path();
            if is_there(&kept) {
                return Err(PodError::Other(anyhow::anyhow!(
                    "{} is not forge's, and {} is taken too. Move one of them away, then run \
                     `forge pod adopt` again.",
                    path.display(),
                    kept.display()
                )));
            }
            let record = kept_record_path();
            assert_shim_write_allowed_journal(&record);
            std::fs::write(&record, format!("{}\n", kept.display()))?;
            std::fs::rename(&path, &kept)?;
            println!(
                "→ {} was there already. It waits as {}; `forge pod unadopt` puts it back.",
                path.display(),
                kept.display()
            );
            crash_if("shim/after-kept")?;
        }
    }
    // Not over a file that has come in this moment.
    write_unless_changed(&path, shim_contents(exe).as_bytes(), None)?;
    set_executable(&path)?;
    Ok(())
}

/// Removes our shim and puts back what this adoption had put aside. A program that somebody has put
/// there since then stays.
fn remove_shim() -> Result<()> {
    let path = shim_path();
    assert_shim_write_allowed(&path);
    match at_shim()? {
        AtShim::Nothing => {}
        at @ (AtShim::Ours | AtShim::LinkToOurs) => remove_ours(&at)?,
        AtShim::Other => println!("! {} is not forge's, so it stays", path.display()),
        AtShim::Unreadable => {
            return Err(PodError::Other(anyhow::anyhow!(
                "{} cannot be read, so forge cannot tell whether it is its own script. Make it readable \
                 or move it away, then run this command again.",
                path.display()
            )));
        }
    }
    let (kept, record) = (kept_path(), kept_record_path());
    if is_there(&record) && is_there(&kept) {
        if is_there(&path) {
            println!("! {} stays beside it", kept.display());
        } else {
            std::fs::rename(&kept, &path)?;
        }
    }
    assert_shim_write_allowed_journal(&record);
    remove_if_there(&record)
}

/// The shim's side-effect is verified, not assumed: present, our own **and** executable.
fn shim_installed() -> Result<bool> {
    use std::os::unix::fs::PermissionsExt;
    Ok(at_shim()? == AtShim::Ours
        && std::fs::metadata(shim_path())?.permissions().mode() & 0o111 != 0)
}

fn set_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)?.permissions();
    perms.set_mode(perms.mode() | 0o755);
    std::fs::set_permissions(path, perms)?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Hook backup — the single restore source, shared by --repair and the standalone script
// ---------------------------------------------------------------------------------------------

pub fn hooks_backup_path() -> PathBuf {
    journal::journal_dir().join("pod-adoption.hooks")
}

/// Which hooks to write down before forge takes their place: those of cosmux that are not written down yet,
/// each with its window — **pure**.
///
/// The rule that keeps rollback un-wedgeable across a resume: only what reads *cosmux* now is an original.
/// After a partial rebind a hook reads *forge*; written down as the "original", it would make the rollback
/// put forge back. A foreign hook is never touched, so it needs no entry, which is why the writer never
/// emits the unset sentinel; [`parse_hook_backup`] still accepts it for forward-compatibility.
pub fn plan_backup(
    session: &str,
    server: &str,
    current: &[(SessionHook, Hook)],
    already: &[HookRestore],
) -> Vec<HookRestore> {
    let original = |(kind, hook): &(SessionHook, Hook)| {
        let restore = HookRestore {
            session: session.to_string(),
            hook: kind.tmux_name().to_string(),
            value: Some(hook.runs.clone()),
            place: Some((hook.place.clone(), server.to_string())),
        };
        let cosmux = classify_hook(Some(&hook.runs)) == HookOwner::Cosmux;
        (cosmux && !already.contains(&restore)).then_some(restore)
    };
    current.iter().filter_map(original).collect()
}

/// Append the pre-rebind cosmux hook values for a session so rollback can restore them verbatim.
///
/// TSV (`session \t hook-name \t value \t window \t run of tmux`) so the standalone shell script can
/// consume it with `flock + rm + tmux` and no JSON parser. Both this binary's `--repair` and the shell
/// script read the same file — one restore source, never two derivations (advisor C5). A forge up to
/// v1.10.0 wrote no window; reading a line with one, it stops with an error of tmux.
fn append_hook_backup(originals: &[HookRestore]) -> Result<()> {
    use std::io::Write as _;
    let path = hooks_backup_path();
    assert_shim_write_allowed_journal(&path);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    for original in originals {
        let value = original.value.as_deref().unwrap_or(UNSET_SENTINEL);
        let (place, server) = original.place.as_ref().map_or(("", ""), |(p, s)| (p, s));
        // A newline or tab in a hook value would corrupt the TSV; tmux writes both as `\n` and `\t`,
        // but assert it so a future format change fails loudly instead of silently.
        debug_assert!(!value.contains('\n') && !value.contains('\t'));
        let (session, hook) = (&original.session, &original.hook);
        writeln!(file, "{session}\t{hook}\t{value}\t{place}\t{server}")?;
    }
    Ok(())
}

/// One restore instruction parsed from the backup TSV.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookRestore {
    pub session: String,
    pub hook: String,
    /// `None` ⇒ the original was unset ⇒ restore with `set-hook -u`.
    pub value: Option<String>,
    /// The tmux id of the window or session it was in, and the run of tmux that gave out that id. `None`:
    /// a forge up to v1.10.0 adopted, and wrote down neither.
    pub place: Option<(String, String)>,
}

/// Parse the backup TSV — **pure**, so the restore plan is testable without tmux. The lines
/// keep their order, and each hook is written down once per adoption.
pub fn parse_hook_backup(text: &str) -> Vec<HookRestore> {
    let mut out: Vec<HookRestore> = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, '\t');
        let (Some(session), Some(hook), Some(value)) = (parts.next(), parts.next(), parts.next())
        else {
            // A forge up to v1.10.0 wrote a second hook of the same window on a line of its own.
            let second = out
                .last()
                .filter(|last| line.starts_with(&format!("{}[", last.hook)));
            if let Some((last, (_, value))) = second.zip(line.split_once("] ")) {
                let value = Some(value.to_string());
                out.push(HookRestore {
                    value,
                    ..last.clone()
                });
            }
            continue;
        };
        let mut parts = value.splitn(3, '\t');
        let value = parts.next().unwrap_or_default();
        let place = parts.next().zip(parts.next());
        let value = if value == UNSET_SENTINEL {
            None
        } else {
            Some(value.to_string())
        };
        out.push(HookRestore {
            session: session.to_string(),
            hook: hook.to_string(),
            value,
            place: place.map(|(place, server)| (place.to_string(), server.to_string())),
        });
    }
    out
}

fn read_hook_backup() -> Result<Vec<HookRestore>> {
    match std::fs::read_to_string(hooks_backup_path()) {
        Ok(text) => Ok(parse_hook_backup(&text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

fn remove_hook_backup() -> Result<()> {
    let path = hooks_backup_path();
    assert_shim_write_allowed_journal(&path);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// The backup file lives beside the journal, so it inherits the journal's temp-dir write guard.
#[cfg(test)]
pub(super) fn assert_shim_write_allowed_journal(path: &Path) {
    let temp = std::env::temp_dir();
    assert!(
        path.starts_with(&temp),
        "REFUSING to write the hook backup outside the temp dir during tests: {}",
        path.display()
    );
}

#[cfg(not(test))]
pub(super) fn assert_shim_write_allowed_journal(_path: &Path) {}

fn hook_name_to_kind(name: &str) -> Option<SessionHook> {
    SessionHook::ALL.into_iter().find(|k| k.tmux_name() == name)
}

// ---------------------------------------------------------------------------------------------
// Orchestration
// ---------------------------------------------------------------------------------------------

/// `forge pod adopt`. Idempotent: a partial adoption resumes rather than restarting.
pub fn adopt() -> Result<i32> {
    Tmux::ensure_installed()?;
    match journal::authority() {
        Authority::Authorized => {
            only_writer()?;
            if !calls_cosmux()? {
                println!("already adopted — forge is the production writer");
                return Ok(0);
            }
            // A forge up to v1.10.0 saw the window in front only, and a session can have come from cosmux
            // since. From here it is an interrupted adoption: no writes until every window is taken over.
            println!("adopted, but a tmux window still calls cosmux: taking it over…");
            adopt_preflight(cosmux_processes_present(), mid_respawn_panes_present()?)?;
            journal::with_lock(|lock| match lock.read()? {
                Some(mut journal) if journal.state == TransitionState::Adopted => {
                    journal.state = TransitionState::Adopting;
                    journal.touch();
                    lock.write(&journal)
                }
                _ => Err(PodError::Other(anyhow::anyhow!(
                    "this adoption was changed in the meantime, so nothing was done"
                ))),
            })?;
            return drive_adopt_steps();
        }
        Authority::InTransition(TransitionState::Adopting) => {
            println!("resuming an interrupted adoption…");
            return drive_adopt_steps();
        }
        Authority::InTransition(_) => {
            return Err(PodError::Other(anyhow::anyhow!(
                "an unadoption is in progress — run `forge pod unadopt` or `forge pod adopt --abort` first"
            )));
        }
        Authority::Recovery(why) => {
            return Err(PodError::Other(anyhow::anyhow!(
                "adoption journal is in recovery: {why}\nRun `forge pod adopt --repair`."
            )));
        }
        Authority::Unadopted => {}
    }

    // Preflight, THEN write `adopting` before any surface mutation.
    adopt_preflight(cosmux_processes_present(), mid_respawn_panes_present()?)?;
    journal::with_lock(|lock| lock.write(&journal::Journal::new(TransitionState::Adopting)))?;
    let record = tmux_record_path();
    assert_shim_write_allowed_journal(&record);
    match Tmux::ask()?.socket {
        Some(socket) => write_atomic(&record, format!("{socket}\n").as_bytes())?,
        None => remove_if_there(&record)?,
    }

    drive_adopt_steps()
}

/// The shared adopt/resume body. Every step reconciles the ledger against the real surface, so
/// re-running it after an interruption is safe (`--resume` never trusts the ledger alone).
fn drive_adopt_steps() -> Result<i32> {
    let exe = current_exe();

    if let Err(e) = reconcile_shim_step(&exe) {
        return stop_or_propagate(e, "shim");
    }
    let sessions = Tmux::list_sessions()?;
    for session in &sessions {
        if let Err(e) = reconcile_hook_step(&exe, session) {
            return stop_or_propagate(e, "hooks");
        }
    }
    if let Err(e) = drain_recoveries(&exe) {
        return stop_or_propagate(e, "drain");
    }

    // Terminal commit: re-reads under the lock, loops back to drain if a late recovery landed.
    loop {
        crash_if("terminal/before")?;
        match journal::commit_terminal()? {
            CommitOutcome::Committed => {
                crash_if("terminal/after")?;
                println!("✓ adopted — forge is now the production writer");
                return Ok(0);
            }
            CommitOutcome::PendingRecoveries(_) => {
                drain_recoveries(&exe)?;
                continue;
            }
            CommitOutcome::IncompleteSteps => {
                return Err(PodError::Other(anyhow::anyhow!(
                    "cannot commit: a ledger step is still pending — re-run `forge pod adopt --resume`"
                )));
            }
            CommitOutcome::NotAdopting => {
                return Err(PodError::Other(anyhow::anyhow!(
                    "journal is not in `adopting` — nothing to commit"
                )));
            }
        }
    }
}

/// A modelled crash leaves disk as-is and stops (the operator re-runs `--resume`). A real error
/// propagates.
fn stop_or_propagate(error: PodError, step: &str) -> Result<i32> {
    if is_injected(&error) {
        eprintln!("adoption interrupted during `{step}` ({error}); state is durable — `--resume`");
        return Err(error);
    }
    Err(error)
}

fn reconcile_shim_step(exe: &Path) -> Result<()> {
    crash_if("shim/before-pending")?;
    // Journal::new(Adopting) already carries shim: Pending, so "write pending" is a no-op the first
    // time; on resume it re-asserts pending before re-verifying the surface.
    set_shim_state(StepState::Pending)?;
    crash_if("shim/after-pending")?;

    journal::with_lock(|lock| {
        // A rollback, also that of the script, can have come in between.
        if lock.read()?.map(|journal| journal.state) != Some(TransitionState::Adopting) {
            return Err(PodError::Other(anyhow::anyhow!(
                "this adoption was rolled back in the meantime, so it stops here"
            )));
        }
        if !shim_installed()? {
            install_shim(exe)?;
        }
        if !shim_installed()? {
            return Err(PodError::Other(anyhow::anyhow!(
                "shim install did not produce an executable at {}",
                shim_path().display()
            )));
        }
        Ok(())
    })?;
    crash_if("shim/after-side-effect")?;

    set_shim_state(StepState::Complete)?;
    crash_if("shim/after-complete")?;
    Ok(())
}

fn hooks_of(owner: HookOwner, session: &str, kind: SessionHook) -> Result<Vec<Hook>> {
    let mut hooks = Tmux::hooks(session, kind)?;
    hooks.retain(|hook| classify_hook(Some(&hook.runs)) == owner);
    Ok(hooks)
}

/// The hooks of cosmux in all windows of a session.
pub(super) fn cosmux_hooks(session: &str, kind: SessionHook) -> Result<Vec<Hook>> {
    hooks_of(HookOwner::Cosmux, session, kind)
}

/// Whether a session has a hook of cosmux in one of its windows.
fn calls_cosmux() -> Result<bool> {
    for session in Tmux::list_sessions()? {
        for kind in SessionHook::ALL {
            if !cosmux_hooks(&session, kind)?.is_empty() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn reconcile_hook_step(exe: &Path, session: &str) -> Result<()> {
    // The hooks of cosmux, in every window; a session forge only needs to touch if there is one.
    let mut cosmux: Vec<(SessionHook, Hook)> = Vec::new();
    for kind in SessionHook::ALL {
        cosmux.extend(cosmux_hooks(session, kind)?.into_iter().map(|h| (kind, h)));
    }
    let owns_cosmux = !cosmux.is_empty();

    // Nothing cosmux-owned and not already recorded → not our session, skip with no ledger entry.
    if !owns_cosmux && step_hook_state(session)?.is_none() {
        return Ok(());
    }

    let marker = format!("hooks:{session}");
    crash_if(&format!("{marker}/before-pending"))?;
    set_hook_state(session, StepState::Pending)?;
    crash_if(&format!("{marker}/after-pending"))?;

    if owns_cosmux {
        // Back up first (write-once, cosmux-only), THEN rebind — so a crash between the two leaves
        // the original recoverable from the backup, never a forge value masquerading as original.
        let server = Tmux::ask()?.server.unwrap_or_default();
        let to_backup = plan_backup(session, &server, &cosmux, &read_hook_backup()?);
        if !to_backup.is_empty() {
            append_hook_backup(&to_backup)?;
        }
        let mut bound: Vec<(SessionHook, &str)> = Vec::new();
        for (kind, hook) in &cosmux {
            // One of forge is enough for a window that had two of cosmux.
            if bound.contains(&(*kind, &hook.place)) {
                Tmux::remove_hook(hook, *kind)?;
            } else {
                Tmux::replace_hook(hook, *kind, &forge_hook(exe, *kind, session))?;
                bound.push((*kind, &hook.place));
            }
        }
    }

    // Verify readback: no hook may still point at cosmux (§1 point 4).
    for kind in SessionHook::ALL {
        if !cosmux_hooks(session, kind)?.is_empty() {
            return Err(PodError::Other(anyhow::anyhow!(
                "session '{session}' hook {} still points at cosmux after rebind",
                kind.tmux_name()
            )));
        }
    }
    crash_if(&format!("{marker}/after-side-effect"))?;

    set_hook_state(session, StepState::Complete)?;
    crash_if(&format!("{marker}/after-complete"))?;
    Ok(())
}

fn drain_recoveries(exe: &Path) -> Result<()> {
    let pending = journal::with_lock(|lock| {
        Ok(lock
            .read()?
            .map(|j| {
                j.pending_recoveries()
                    .into_iter()
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default())
    })?;

    for pane_id in pending {
        // The recovery intent is keyed by session; respawn that session's dead panes inline now
        // that we are draining, then mark complete.
        let session = pane_id.split(':').next().unwrap_or(&pane_id).to_string();
        let _ = exe; // recovery uses forge's own respawn path via recover::pane_recover
        super::recover::pane_recover_inline(&session)?;
        journal::complete_recovery(&pane_id)?;
    }
    Ok(())
}

/// `forge pod unadopt` — the mirror machine. Restores every hook, removes the shim, removes the
/// journal, under the same lock.
pub fn unadopt() -> Result<i32> {
    Tmux::ensure_installed()?;
    match journal::authority() {
        Authority::Unadopted => {
            println!("not adopted — nothing to roll back");
            return Ok(0);
        }
        Authority::Recovery(why) => {
            return Err(PodError::Other(anyhow::anyhow!(
                "journal is in recovery: {why}\nRun `forge pod adopt --repair`."
            )));
        }
        _ => {}
    }
    rollback_surfaces()?;
    println!("✓ unadopted — cosmux is the production writer again");
    Ok(0)
}

/// `forge pod adopt --repair` — deterministic rollback to `unadopted` from any inconsistent journal
/// (§1.5: repair never guesses direction; it reconciles every surface back to cosmux).
pub fn repair() -> Result<i32> {
    Tmux::ensure_installed()?;
    rollback_surfaces()?;
    println!("✓ repaired — rolled back to unadopted; cosmux is the production writer");
    Ok(0)
}

/// `--abort` is repair by another name: reverse every surface, land on `unadopted`.
pub fn abort() -> Result<i32> {
    repair()
}

/// The socket of the tmux whose sessions were adopted. A forge up to v1.10.0 wrote none.
fn tmux_record_path() -> PathBuf {
    journal::journal_dir().join("pod-adoption.tmux")
}

/// The sessions of the backup that have ended since the adoption. With a session its hooks are gone, so
/// there is nothing to put back. An error when tmux cannot say it, when this is another tmux than the
/// adopted one, and when the session only has another name now: its hooks would still call forge.
fn ended(now: &Asked, restores: &[HookRestore]) -> Result<Vec<String>> {
    let adopted = match std::fs::read_to_string(tmux_record_path()) {
        Ok(socket) => Some(socket.trim_end().to_string()),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let socket = now.socket.clone().unwrap_or_else(|| "its socket".into());
    if let Some(adopted) = adopted.filter(|adopted| *adopted != socket) {
        return Err(PodError::Other(anyhow::anyhow!(
            "the sessions were adopted in the tmux on {adopted}, and this is the one on {socket}. Run the \
             command where the other one answers, for example with the same TMUX_TMPDIR."
        )));
    }
    let mut gone: Vec<String> = Vec::new();
    for restore in restores {
        if !now.sessions.contains(&restore.session) && !gone.contains(&restore.session) {
            gone.push(restore.session.clone());
        }
    }
    let known = |name: &String| restores.iter().any(|restore| restore.session == *name);
    for name in now.sessions.iter().filter(|name| !known(name)) {
        for kind in SessionHook::ALL {
            let hooks = hooks_of(HookOwner::Forge, name, kind)?;
            let calls = |old: &&String| hooks.iter().any(|h| h.runs.contains(&hook_log(old)));
            if let Some(old) = gone.iter().find(calls) {
                return Err(PodError::Other(anyhow::anyhow!(
                    "the session '{name}' was called '{old}' at the adoption, and its hooks still call \
                     forge. Give it the old name for a moment (`tmux rename-session`), then run this again."
                )));
            }
        }
    }
    for name in &gone {
        println!("→ the session '{name}' has ended since, so it has no hook to put back");
    }
    if !gone.is_empty() && now.sessions.is_empty() {
        println!(
            "! asked was the tmux on {socket}, which has no session any more. If you have sessions in \
             another one, end them and start them again: their hooks still call forge."
        );
    }
    Ok(gone)
}

/// Put every hook back into the window or session where it was, whatever is in front now.
///
/// The id of the window says where, as long as it is the same run of tmux. What forge still has in the
/// session after that gets the old value too: a forge up to v1.10.0 wrote down no window, and a pod that
/// was started anew has other ones.
fn put_hooks_back(restores: &[HookRestore], gone: &[String], server: Option<&str>) -> Result<()> {
    let there = match server {
        Some(_) => Tmux::all_places()?,
        None => Vec::new(),
    };
    let mut homeless: Vec<&HookRestore> = Vec::new();
    for restore in restores {
        let Some(kind) = hook_name_to_kind(&restore.hook) else {
            continue;
        };
        let place = restore.place.as_ref();
        let place = place.filter(|(place, of)| server == Some(of) && there.contains(place));
        match place {
            Some((place, _)) => put_back(place, kind, restore.value.as_deref())?,
            None => homeless.push(restore),
        }
    }
    for restore in restores.iter().filter(|r| !gone.contains(&r.session)) {
        let Some(kind) = hook_name_to_kind(&restore.hook) else {
            continue;
        };
        let session = &restore.session;
        let left = hooks_of(HookOwner::Forge, session, kind)?;
        for hook in &left {
            match &restore.value {
                Some(value) => Tmux::replace_hook(hook, kind, value)?,
                None => Tmux::remove_hook(hook, kind)?,
            }
        }
        // Verified before the journal goes: no window of the session calls forge any more.
        if !hooks_of(HookOwner::Forge, session, kind)?.is_empty() {
            return Err(PodError::Other(anyhow::anyhow!(
                "rollback did not restore session '{session}' hook {} off forge",
                restore.hook
            )));
        }
        let Some(value) = restore
            .value
            .as_ref()
            .filter(|_| homeless.contains(&restore))
        else {
            continue;
        };
        // The window was closed since, or an older forge did not write down which one it was.
        let closed = restore
            .place
            .as_ref()
            .is_some_and(|(_, of)| server == Some(of));
        let back = Tmux::hooks(session, kind)?
            .iter()
            .any(|hook| hook.runs == *value);
        if !back || closed && left.is_empty() {
            println!(
                "! a {} hook of the session '{session}' goes nowhere: its window, or forge's hook in it, is \
                 not there any more. It was: {value}",
                restore.hook
            );
        }
    }
    Ok(())
}

/// Put a hook back at the place of forge's. A run before this one can have done it already.
fn put_back(place: &str, kind: SessionHook, value: Option<&str>) -> Result<()> {
    let there = Tmux::hooks_at(place, kind)?;
    let forge = |hook: &&Hook| classify_hook(Some(&hook.runs)) == HookOwner::Forge;
    match (there.iter().find(forge), value) {
        (_, Some(value)) if there.iter().any(|hook| hook.runs == value) => Ok(()),
        (Some(hook), Some(value)) => Tmux::replace_hook(hook, kind, value),
        (Some(hook), None) => Tmux::remove_hook(hook, kind),
        (None, Some(value)) => Tmux::add_hook(place, kind, value),
        (None, None) => Ok(()),
    }
}

/// Restore hooks from the backup, remove the shim, remove the backup, remove the journal — the
/// shared teardown for unadopt / --abort / --repair. Restores are verified before the journal is
/// removed, so a failed restore leaves the journal in place to retry rather than declaring success.
fn rollback_surfaces() -> Result<()> {
    // FREEZE FIRST (regate-15 P1-1): write `unadopting` under the lock BEFORE any surface change.
    // Store-write authority is a lock-free journal read (`state::save` → `require_production_write`);
    // if the journal still read `adopted` while we restore cosmux hooks, forge would stay authorized
    // with cosmux hooks already back = a dual-writer window. `unadopting` is `InTransition`, which
    // refuses production writes throughout the rollback. Written unconditionally (not read-modify)
    // so it also freezes a corrupt/unreadable journal, whose direction is deterministically rollback.
    journal::with_lock(|lock| {
        let mut journal = journal::Journal::new(TransitionState::Unadopting);
        journal.touch();
        lock.write(&journal)
    })?;

    let restores = read_hook_backup()?;
    let now = Tmux::ask()?;
    let gone = ended(&now, &restores)?;
    put_hooks_back(&restores, &gone, now.server.as_deref())?;

    journal::with_lock(|_| remove_shim())?;
    remove_hook_backup()?;
    remove_if_there(&tmux_record_path())?;
    // Journal removal is last: while it exists, authority stays frozen; once gone, `unadopted`.
    journal::with_lock(|lock| lock.remove())?;
    Ok(())
}

// -- journal step mutators (all under the lock) -------------------------------------------------

fn set_shim_state(state: StepState) -> Result<()> {
    journal::with_lock(|lock| {
        if let Some(mut journal) = lock.read()? {
            journal.steps.shim = state;
            journal.touch();
            lock.write(&journal)?;
        }
        Ok(())
    })
}

fn set_hook_state(session: &str, state: StepState) -> Result<()> {
    journal::with_lock(|lock| {
        if let Some(mut journal) = lock.read()? {
            journal.steps.hooks.insert(session.to_string(), state);
            journal.touch();
            lock.write(&journal)?;
        }
        Ok(())
    })
}

fn step_hook_state(session: &str) -> Result<Option<StepState>> {
    journal::with_lock(|lock| {
        Ok(lock
            .read()?
            .and_then(|j| j.steps.hooks.get(session).copied()))
    })
}

// -- environment probes -------------------------------------------------------------------------

/// cosmux is a CLI, not a daemon, so this is normally empty; a hit means someone is mid-invocation.
fn cosmux_processes_present() -> bool {
    std::process::Command::new("pgrep")
        .args(["-x", "cosmux"])
        .output()
        .map(|out| out.status.success() && !out.stdout.is_empty())
        .unwrap_or(false)
}

/// Any session with a currently-dead pane is mid-respawn territory.
fn mid_respawn_panes_present() -> Result<bool> {
    for session in Tmux::list_sessions()? {
        if Tmux::list_panes_for(&session)?
            .lines()
            .any(|line| line.starts_with("1|"))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    // -- classify_hook (pure) ------------------------------------------------------------------

    #[test]
    fn classifies_the_three_hook_owners_and_foreign() {
        assert_eq!(classify_hook(None), HookOwner::Absent);
        assert_eq!(classify_hook(Some("  ")), HookOwner::Absent);
        assert_eq!(
            classify_hook(Some(
                "run-shell '/usr/bin/cosmux _pane-recover demo >> /tmp/cosmux-demo.log 2>&1'"
            )),
            HookOwner::Cosmux
        );
        assert_eq!(
            classify_hook(Some(
                "run-shell '/home/x/.local/bin/forge pod _pane-recover demo >> /tmp/forge-pod-demo.log 2>&1'"
            )),
            HookOwner::Forge
        );
        assert_eq!(
            classify_hook(Some("run-shell 'my-own-monitor.sh'")),
            HookOwner::Foreign
        );
    }

    #[test]
    fn a_forge_hook_string_round_trips_to_forge_ownership() {
        // The classifier and the builder must agree, or adopt would rebind its own hooks forever.
        let hook = forge_hook(Path::new("/opt/forge"), SessionHook::PaneDied, "sess");
        assert_eq!(classify_hook(Some(&hook)), HookOwner::Forge);
        let hook = forge_hook(Path::new("/opt/forge"), SessionHook::ClientDetached, "sess");
        assert_eq!(classify_hook(Some(&hook)), HookOwner::Forge);
    }

    // -- preflight (pure) ----------------------------------------------------------------------

    #[test]
    fn preflight_refuses_both_unsafe_conditions_and_passes_when_clear() {
        assert!(adopt_preflight(false, false).is_ok());
        assert!(
            adopt_preflight(true, false)
                .unwrap_err()
                .to_string()
                .contains("cosmux` process")
        );
        assert!(
            adopt_preflight(false, true)
                .unwrap_err()
                .to_string()
                .contains("mid-respawn")
        );
    }

    // -- hook backup parse (pure) --------------------------------------------------------------

    #[test]
    fn hook_backup_round_trips_including_the_unset_sentinel() {
        let text =
            format!("demo\tpane-died\trun-shell \"x\"\ndemo\tclient-detached\t{UNSET_SENTINEL}\n");
        let restores = parse_hook_backup(&text);
        assert_eq!(restores.len(), 2);
        assert_eq!(restores[0].value.as_deref(), Some("run-shell \"x\""));
        assert_eq!(
            restores[1].value, None,
            "the unset sentinel must parse back to a `set-hook -u`"
        );
    }

    #[test]
    fn backup_captures_only_cosmux_originals_never_an_already_rebound_forge_hook() {
        // The resume-after-partial-rebind trap: a real crash between rebinding pane-died and
        // client-detached leaves pane-died reading *forge*. On resume, the backup must NOT record
        // that forge value as the "original" — it would make rollback restore to forge and wedge.
        let cosmux_pd =
            "run-shell '/usr/bin/cosmux _pane-recover s >> /tmp/cosmux-s.log 2>&1'".to_string();
        let forge_pd = forge_hook(Path::new("/opt/forge"), SessionHook::PaneDied, "s");
        let cosmux_cd =
            "run-shell '/usr/bin/cosmux _after-detach s >> /tmp/cosmux-s.log 2>&1'".to_string();

        let hook = |place: &str, index, runs: &str| Hook {
            place: place.into(),
            index,
            runs: runs.into(),
        };
        // First pass: cosmux in two windows and in the session, and one hook of the user's own.
        let current = vec![
            (SessionHook::PaneDied, hook("@1", 0, &cosmux_pd)),
            (SessionHook::PaneDied, hook("@1", 1, "run-shell my-own")),
            (SessionHook::PaneDied, hook("@2", 0, &cosmux_pd)),
            (SessionHook::ClientDetached, hook("$0", 0, &cosmux_cd)),
        ];
        let plan = plan_backup("s", "7.7", &current, &[]);
        let places = |plan: &[HookRestore]| -> Vec<String> {
            let place = |r: &HookRestore| r.place.clone().unwrap().0;
            plan.iter().map(place).collect()
        };
        assert_eq!(places(&plan), ["@1", "@2", "$0"]);

        // Resume after a partial rebind: the first window is captured AND reads forge now, the second is
        // captured and still reads cosmux. Only what is not captured comes along, and never forge.
        let resumed = vec![
            (SessionHook::PaneDied, hook("@1", 0, &forge_pd)),
            (SessionHook::PaneDied, hook("@2", 0, &cosmux_pd)),
            (SessionHook::ClientDetached, hook("$0", 0, &cosmux_cd)),
        ];
        let rest = plan_backup("s", "7.7", &resumed, &plan[..2]);
        assert_eq!(places(&rest), ["$0"]);
        assert_eq!(rest[0].value.as_deref(), Some(cosmux_cd.as_str()));
        // Another run of tmux gives out the same ids for other windows.
        let other = plan_backup("s", "8.8", &resumed, &plan);
        assert_eq!(places(&other), ["@2", "$0"]);
    }

    #[test]
    fn hook_backup_reads_lines_with_and_without_a_window() {
        let text = "s\tpane-died\tone\npane-died[1] two\ns\tpane-died\tthree\t@4\t7.7\n";
        let read = parse_hook_backup(text);
        let values: Vec<_> = read.iter().map(|r| r.value.as_deref().unwrap()).collect();
        assert_eq!(values, ["one", "two", "three"]);
        assert_eq!(read[0].place, None);
        assert_eq!(read[1].session, "s");
        assert_eq!(read[2].place, Some(("@4".into(), "7.7".into())));
    }

    #[test]
    fn hook_backup_skips_blank_and_malformed_lines() {
        let restores = parse_hook_backup("\n\ngarbage-no-tabs\ndemo\tpane-died\tv\n");
        assert_eq!(restores.len(), 1);
        assert_eq!(restores[0].session, "demo");
    }

    // -- injection gating ----------------------------------------------------------------------

    #[test]
    fn injection_is_unreachable_without_a_redirected_journal() {
        use crate::pod::ENV_LOCK;
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev_journal = std::env::var_os(journal::JOURNAL_DIR_ENV);
        let prev_fail = std::env::var_os(FAIL_AT_ENV);
        unsafe {
            std::env::remove_var(journal::JOURNAL_DIR_ENV);
            std::env::set_var(FAIL_AT_ENV, "shim/before-pending");
        }
        // No journal redirect ⇒ injection disabled ⇒ the marker is inert.
        assert!(
            crash_if("shim/before-pending").is_ok(),
            "failure injection must be unreachable against the live journal"
        );
        unsafe {
            match prev_journal {
                Some(v) => std::env::set_var(journal::JOURNAL_DIR_ENV, v),
                None => std::env::remove_var(journal::JOURNAL_DIR_ENV),
            }
            match prev_fail {
                Some(v) => std::env::set_var(FAIL_AT_ENV, v),
                None => std::env::remove_var(FAIL_AT_ENV),
            }
        }
    }

    #[test]
    fn shim_contents_execs_forge_pod() {
        let body = shim_contents(Path::new("/opt/forge"));
        assert!(body.starts_with("#!/usr/bin/env bash"));
        assert!(body.contains("exec '/opt/forge' pod \"$@\""));
    }

    #[test]
    #[should_panic(expected = "REFUSING to install the shim outside the temp dir")]
    fn installing_the_live_shim_panics_under_test() {
        assert_shim_write_allowed(&expand_path("~/.local/bin/cosmux"));
    }
}
