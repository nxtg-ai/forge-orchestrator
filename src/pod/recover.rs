//! Dead-pane recovery — vendored from cosmux v0.4.2 `recover.rs`, plus the `.forge/` synergy.
//!
//! Invoked by the tmux `pane-died` hook. It re-spawns the dead pane in place from the store's
//! record of the original cwd and command.
//!
//! # `.forge/` synergy (directive item 4)
//!
//! When a recovered pane carries a `task:` binding, recovery also **re-claims that task** and
//! appends a `PaneRecovered` event to `.forge/events.jsonl`. Per RFC-0001 §3.1 a new `EventType`
//! variant is a MINOR schema change, and §3.2.2/§3.2.3 are exactly what make that safe for older
//! readers: an unknown variant maps to a catch-all rather than erroring the batch.
//!
//! Recovery is **best-effort by design** — it runs from a tmux hook where nothing surfaces an
//! error to a human. A failure to log an event must never prevent the pane from being respawned.

use super::error::Result;
use super::hooks::{HookKind, run_hooks};
use super::state::{self, PaneState};
use super::tmux::Tmux;

/// One dead pane, resolved against the store record that describes how to rebuild it.
#[derive(Debug, Clone, PartialEq)]
pub struct DeadPane {
    pub window: String,
    pub index: usize,
    /// tmux's own id of the pane (`%4`).
    pub id: String,
    pub cwd: String,
    pub command: String,
    pub task: Option<String>,
}

/// What `tmux list-panes` says about the dead panes: those whose record is sure, and why the others stay
/// dead. **Pure**, so the mapping is testable. The format is that of [`Tmux::list_panes_for`].
///
/// A wrong record starts a command in a pane, and in a folder, where nobody wants it. So a pane is known by
/// the mark that `start` gave it. A pod without marks was started by an older forge or by cosmux: there the
/// place in the window counts, as long as the window has the panes of the record. cosmux takes the number
/// that tmux gives the pane, minus one, which is the pane before it with the `pane-base-index` 0 of tmux.
pub fn parse_dead_panes(listing: &str, pod: &state::PodState) -> (Vec<DeadPane>, Vec<String>) {
    struct Line<'a> {
        dead: bool,
        index: usize,
        id: &'a str,
        window: &'a str,
        /// The window and the pane of the record, of a pane that this session was started with.
        mark: Option<(usize, usize)>,
        name: &'a str,
    }
    let lines: Vec<Line> = listing
        .lines()
        .filter_map(|line| {
            let parts: Vec<&str> = line.splitn(7, '|').collect();
            let [dead, index, id, window, session, mark, name] = parts[..] else {
                return None;
            };
            let mark = || {
                let (place, of) = mark.rsplit_once('.')?;
                let (window, pane) = place.split_once('.')?;
                (of == session).then_some((window.parse().ok()?, pane.parse().ok()?))
            };
            Some(Line {
                dead: dead == "1",
                index: index.parse().ok()?,
                id,
                window,
                mark: mark(),
                name,
            })
        })
        .collect();
    let marked = lines.iter().any(|line| line.mark.is_some());

    let record = |line: &Line| -> std::result::Result<&PaneState, String> {
        if let Some((window, pane)) = line.mark {
            let window = pod.windows.get(window);
            return window
                .and_then(|window| window.panes.get(pane))
                .ok_or_else(|| "the list of pods does not have it".into());
        }
        if marked {
            return Err("it is not one that the pod was started with".into());
        }
        let in_window: Vec<&Line> = lines.iter().filter(|l| l.window == line.window).collect();
        let twice = |l: &Line| l.name == line.name && l.window != line.window;
        let mut named = pod.windows.iter().filter(|w| w.name == line.name);
        let window = match (named.next(), named.next()) {
            (Some(window), None) if !lines.iter().any(twice) => window,
            (None, _) => return Err("the list of pods has no window of that name".into()),
            _ => return Err("more than one window has that name".into()),
        };
        if in_window.len() != window.panes.len() {
            return Err(format!(
                "the window has {} pane(s) now and {} in the list of pods, so it is not sure which one \
                 this is",
                in_window.len(),
                window.panes.len()
            ));
        }
        let place = in_window.iter().position(|l| l.id == line.id);
        place
            .and_then(|place| window.panes.get(place))
            .ok_or_else(|| "the list of pods does not have it".into())
    };

    let (mut dead, mut left) = (Vec::new(), Vec::new());
    for line in lines.iter().filter(|line| line.dead) {
        match record(line) {
            Ok(record) => dead.push(DeadPane {
                window: line.name.to_string(),
                index: line.index,
                id: line.id.to_string(),
                cwd: record.cwd.clone(),
                command: record.command.clone(),
                task: record.task.clone(),
            }),
            Err(why) => left.push(format!("{}.{}: {why}", line.name, line.index)),
        }
    }
    (dead, left)
}

/// The tmux `pane-died` hook entry point.
///
/// During an in-flight adoption forge holds no production authority yet, so respawning here would
/// act ahead of the single-writer cutover. Instead it records a **durable** recovery intent (§1.5
/// step 3, round-7 C3) that the adopt drain executes once the transition is safe. In every other
/// state it recovers inline, exactly as before.
///
/// The disposition is driven by [`journal::append_recovery`]'s **atomic locked outcome**, not by a
/// separate `authority()` pre-check. An earlier version read `authority()` and then appended in two
/// steps: if the terminal commit won the lock in between, the append returned `NotAdopting` and the
/// pane was neither deferred nor recovered — stranded (Codex regate-15 P1-3). Appending
/// unconditionally makes the state decision happen once, inside the lock: `NotAdopting` now means
/// "forge already holds authority (or never adopted)", so recover inline immediately.
pub fn pane_recover(session: &str) -> Result<()> {
    match disposition(&super::journal::append_recovery(session)?) {
        Disposition::Deferred => {
            tracing::info!("pane-recover: adoption in flight, deferred recovery for '{session}'");
            Ok(())
        }
        Disposition::RecoverInline => pane_recover_inline(session),
    }
}

/// What to do with a pane given the atomic append outcome — **pure**, so the strand-fix is pinned
/// without needing to reproduce the race.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Disposition {
    /// A durable intent was recorded; the adopt drain will respawn it.
    Deferred,
    /// Forge holds authority (adopted) or never adopted — respawn now.
    RecoverInline,
}

fn disposition(outcome: &super::journal::AppendOutcome) -> Disposition {
    use super::journal::AppendOutcome;
    match outcome {
        AppendOutcome::Appended | AppendOutcome::AlreadyPresent(_) => Disposition::Deferred,
        // `NotAdopting` is returned atomically by `append_recovery` under the journal lock, so it
        // also covers the race the old two-step TOCTOU stranded: the terminal commit took the lock
        // between the (removed) authority read and the append. Either way, recover inline.
        AppendOutcome::NotAdopting => Disposition::RecoverInline,
    }
}

/// Respawn every dead pane in a session immediately. Used both in the normal (adopted / unadopted)
/// path and by the adopt drain once deferral is over.
pub fn pane_recover_inline(session: &str) -> Result<()> {
    let Some(pod_state) = state::pod(session)? else {
        tracing::warn!("pane-recover: no state for pod '{session}'");
        return Ok(());
    };

    // Tri-state existence: only a CONFIRMED absent session (server up, session gone) is benign.
    // An unreachable server is an ERROR that must surface — collapsing it to "gone" would let a
    // dead-server recovery silently no-op (regate round-2 A).
    match Tmux::session_existence(session) {
        super::tmux::Existence::ConfirmedAbsent => {
            tracing::warn!(
                "pane-recover: session '{session}' no longer exists; nothing to recover"
            );
            return Ok(());
        }
        super::tmux::Existence::Error(why) => {
            return Err(super::error::PodError::Other(anyhow::anyhow!(
                "pane-recover: cannot determine whether session '{session}' exists \
                 (tmux server unreachable): {why}"
            )));
        }
        super::tmux::Existence::Present => {}
    }

    // Route through the socket-aware, exit-validated adapter — never a raw `tmux` (which would
    // ignore FORGE_POD_TMUX_SOCKET and swallow the exit status).
    let listing = Tmux::list_panes_for(session)?;

    let (dead, left) = parse_dead_panes(&listing, &pod_state);
    // This runs in a tmux hook, so it goes to the log file of the pod.
    for pane in left {
        eprintln!(
            "forge: pod '{session}' has a dead pane that stays dead, {pane}. `forge pod reload` starts the \
             whole pod anew."
        );
    }
    for mut pane in dead {
        tracing::info!(
            "pane-recover: found dead pane {}.{}",
            pane.window,
            pane.index
        );
        // Older versions stored a relative folder. This runs in a tmux hook, where that is some other
        // folder, so tmux says where the pane started.
        if std::path::Path::new(&pane.cwd).is_relative() {
            match Tmux::pane_start_path(&pane.id) {
                Ok(Some(dir)) => pane.cwd = dir,
                other => eprintln!(
                    "forge: pod '{session}' was started by an older version, and tmux does not say \
                     where pane {}.{} started ({}). It restarts in '{}'. Start the pod again to \
                     store the folder.",
                    pane.window,
                    pane.index,
                    other
                        .err()
                        .map_or("it needs a newer tmux".into(), |e| e.to_string()),
                    pane.cwd
                ),
            }
        }
        let target = &pane.id;
        // Without `-k`: when two panes die together, two of these run, and only one of them starts it.
        if let Err(e) = Tmux::run(&["respawn-pane", "-t", target, "-c", &pane.cwd]) {
            tracing::warn!("pane-recover: {}.{}: {e}", pane.window, pane.index);
            continue;
        }
        if !pane.command.is_empty() {
            let _ = Tmux::run(&["send-keys", "-t", target, &pane.command, "Enter"]);
        }

        if let Some(task_id) = &pane.task {
            // Best-effort: a failure here is logged, never allowed to abort recovery.
            if let Err(error) = record_task_recovery(session, task_id, &pane) {
                tracing::warn!("pane-recover: could not record recovery for {task_id}: {error}");
            }
        }
    }

    if !pod_state.on_pane_dead.is_empty() {
        run_hooks(HookKind::OnPaneDead, &pod_state.on_pane_dead, session)?;
    }
    Ok(())
}

/// Append a `PaneRecovered` event for a task-bound pane.
///
/// Writes to the `.forge/` directory of the pane's own working directory — the project the pane
/// was running in — rather than assuming a single global project.
fn record_task_recovery(session: &str, task_id: &str, pane: &DeadPane) -> anyhow::Result<()> {
    if std::path::Path::new(&pane.cwd).is_relative() {
        anyhow::bail!("the folder of the pane is not known");
    }
    let forge_dir = std::path::Path::new(&pane.cwd).join(".forge");
    if !forge_dir.is_dir() {
        // The pane is not inside a forge project; the binding is inert, not an error.
        return Ok(());
    }
    crate::core::file_name::links_stay_inside(std::path::Path::new(&pane.cwd))?;

    let logger = crate::core::event::EventLogger::new(&forge_dir);
    let event = crate::core::event::ForgeEvent::new(
        crate::core::event::EventType::PaneRecovered,
        format!(
            "pane {}.{} in pod '{session}' died and was respawned; task re-claimed",
            pane.window, pane.index
        ),
    )
    .with_task(task_id)
    .with_metadata(serde_json::json!({
        "pod": session,
        "window": pane.window,
        "pane_index": pane.index,
        "command": pane.command,
    }));
    logger.log(&event)?;
    Ok(())
}

pub fn after_detach(session: &str) -> Result<()> {
    let Some(pod_state) = state::pod(session)? else {
        return Ok(());
    };
    if pod_state.after_detach.is_empty() {
        return Ok(());
    }
    run_hooks(HookKind::AfterDetach, &pod_state.after_detach, session)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pod::state::{PodState, WindowState};

    fn pod_with(panes: Vec<PaneState>) -> PodState {
        PodState {
            status: "running".into(),
            started_at: "2026-07-18T00:00:00Z".into(),
            source_path: "/tmp/p.yaml".into(),
            windows: vec![WindowState {
                name: "main".into(),
                panes,
            }],
            on_pane_dead: vec![],
            after_detach: vec![],
        }
    }

    fn pane(cwd: &str, command: &str, task: Option<&str>) -> PaneState {
        PaneState {
            index: 0,
            cwd: cwd.into(),
            command: command.into(),
            task: task.map(String::from),
        }
    }

    fn commands(listing: &str, pod: &PodState) -> Vec<String> {
        let (dead, _) = parse_dead_panes(listing, pod);
        dead.into_iter().map(|pane| pane.command).collect()
    }

    fn abc() -> PodState {
        pod_with(vec![
            pane("/a", "cmd-a", None),
            pane("/b", "cmd-b", None),
            pane("/c", "cmd-c", None),
        ])
    }

    #[test]
    fn only_dead_panes_are_recovered() {
        let pod = pod_with(vec![pane("/a", "cmd-a", None), pane("/b", "cmd-b", None)]);
        let (dead, left) = parse_dead_panes("0|1|%4|@0|$0||main\n1|2|%5|@0|$0||main\n", &pod);
        assert_eq!(dead.len(), 1, "a live pane must not be respawned");
        assert_eq!(
            (dead[0].command.as_str(), dead[0].id.as_str()),
            ("cmd-b", "%5")
        );
        assert_eq!(dead[0].cwd, "/b");
        assert!(left.is_empty());
    }

    /// `pane-base-index` is 0 unless the user sets it. Each pane gets its own command either way.
    #[test]
    fn a_pane_without_a_mark_is_known_by_its_place_not_by_its_number() {
        for base in [0, 1, 5] {
            let line = |n: usize| format!("1|{}|%{n}|@0|$0||main\n", base + n);
            let listing = line(0) + &line(1) + &line(2);
            assert_eq!(
                commands(&listing, &abc()),
                ["cmd-a", "cmd-b", "cmd-c"],
                "{base}"
            );
        }
    }

    #[test]
    fn a_mark_counts_more_than_the_place_and_the_name() {
        // The first one was closed, the last one moved into a window of another name.
        let listing = "1|0|%2|@0|$7|0.1.$7|main\n0|1|%9|@0|$7||main\n1|0|%3|@4|$7|0.2.$7|mine\n";
        assert_eq!(commands(listing, &abc()), ["cmd-b", "cmd-c"]);
    }

    #[test]
    fn a_pane_that_is_not_sure_stays_dead_and_says_why() {
        let two = |name: &str| {
            let mut pod = abc();
            pod.windows.push(pod.windows[0].clone());
            pod.windows[1].name = name.into();
            pod
        };
        let whole = |window: &str, name: &str| {
            let line = |n| format!("1|{n}|%{window}{n}|@{window}|$0||{name}\n");
            line(0) + &line(1) + &line(2)
        };
        for (listing, pod, why) in [
            // One was closed, or one was added.
            (
                "1|0|%1|@0|$0||main\n0|1|%2|@0|$0||main\n".into(),
                abc(),
                "2 pane(s) now and 3",
            ),
            (
                whole("0", "main") + "0|3|%8|@0|$0||main\n",
                abc(),
                "4 pane(s) now and 3",
            ),
            (whole("0", "ghost"), abc(), "no window of that name"),
            // The name is there twice: in tmux, in the record, in both.
            (
                whole("0", "main") + &whole("1", "main"),
                abc(),
                "more than one window",
            ),
            (whole("0", "main"), two("main"), "more than one window"),
            (
                whole("0", "main") + &whole("1", "main"),
                two("main"),
                "more than one window",
            ),
            // The pod has marks, and this pane has none, or that of another pod.
            (
                "1|0|%1|@0|$0||main\n0|1|%2|@0|$0|0.1.$0|main\n".into(),
                abc(),
                "started with",
            ),
            (
                "1|0|%1|@0|$0|0.0.$5|main\n0|1|%2|@0|$0|0.1.$0|main\n".into(),
                abc(),
                "started with",
            ),
            (
                "1|0|%1|@0|$0|0.9.$0|main\n".into(),
                abc(),
                "does not have it",
            ),
        ] {
            let (dead, left) = parse_dead_panes(&listing, &pod);
            assert!(dead.is_empty(), "{listing}{dead:?}");
            assert!(
                !left.is_empty() && left.iter().all(|l| l.contains(why)),
                "{left:?}"
            );
        }
    }

    #[test]
    fn malformed_lines_are_skipped() {
        for listing in [
            "garbage\n",
            "1|notanumber|%4|@0|$0||main\n",
            "1|1|%4|main\n",
            "",
        ] {
            assert_eq!(
                parse_dead_panes(listing, &abc()),
                (vec![], vec![]),
                "{listing}"
            );
        }
    }

    #[test]
    fn disposition_routes_notadopting_to_inline_recovery() {
        use super::super::journal::AppendOutcome;
        use super::super::journal::StepState;
        // The strand-fix, pinned: the race outcome (`NotAdopting`, which journal.rs proves the
        // terminal commit produces when it wins the lock) must recover inline, never be dropped.
        assert_eq!(
            disposition(&AppendOutcome::NotAdopting),
            Disposition::RecoverInline
        );
        assert_eq!(disposition(&AppendOutcome::Appended), Disposition::Deferred);
        assert_eq!(
            disposition(&AppendOutcome::AlreadyPresent(StepState::Pending)),
            Disposition::Deferred
        );
    }

    #[test]
    fn task_binding_is_carried_through_recovery() {
        let pod = pod_with(vec![pane("/proj", "ccyolo", Some("T-042"))]);
        let (dead, _) = parse_dead_panes("1|1|%4|@0|$0||main\n", &pod);
        assert_eq!(dead[0].task.as_deref(), Some("T-042"));
    }

    #[test]
    fn pane_without_a_task_binding_recovers_with_no_task() {
        let pod = pod_with(vec![pane("/proj", "htop", None)]);
        let (dead, _) = parse_dead_panes("1|1|%4|@0|$0||main\n", &pod);
        assert_eq!(dead[0].task, None);
    }

    #[test]
    fn recording_into_a_non_forge_directory_is_inert_not_an_error() {
        let dir = std::env::temp_dir().join(format!("forge-pod-norecord-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = DeadPane {
            window: "main".into(),
            index: 1,
            id: "%4".into(),
            cwd: dir.display().to_string(),
            command: "x".into(),
            task: Some("T-1".into()),
        };
        assert!(
            record_task_recovery("pod", "T-1", &p).is_ok(),
            "a pane outside a forge project must not error"
        );
        assert!(!dir.join(".forge").exists(), "and must not create .forge");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recording_appends_a_pane_recovered_event() {
        let dir = std::env::temp_dir().join(format!("forge-pod-record-{}", std::process::id()));
        let forge = dir.join(".forge");
        std::fs::create_dir_all(&forge).unwrap();
        let p = DeadPane {
            window: "main".into(),
            index: 1,
            id: "%4".into(),
            cwd: dir.display().to_string(),
            command: "ccyolo".into(),
            task: Some("T-042".into()),
        };
        record_task_recovery("mypod", "T-042", &p).expect("record");

        let log = std::fs::read_to_string(forge.join("events.jsonl")).expect("events written");
        assert!(log.contains("pane_recovered"), "{log}");
        assert!(log.contains("T-042"), "{log}");
        assert!(log.contains("mypod"), "{log}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
