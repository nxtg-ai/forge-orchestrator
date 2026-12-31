//! The user's yes, before forge starts agents or a project's own checks.
//!
//! A project carries its tasks, its settings and its scripts with it, and it may come from someone
//! else. So it alone never starts a program: the user says yes once per project, and forge keeps
//! that in the user's own `~/.forge/allowed/`, by the project's real path. The yes covers the
//! settings and the checks it was given for. When the project then asks for more, forge asks again.

use crate::core::quality_gate::{QualityGate, detect_gates, npm_settings};
use crate::core::state::{ForgeState, StateManager};
use crate::core::task::{TaskManager, TaskStatus};
use crate::core::whole_file::write_atomic;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

/// The agents by their names in `state.json`.
pub const AGENTS: [&str; 3] = ["claude", "codex", "gemini"];

/// What a command is about to start.
pub struct Start<'a> {
    /// Tasks that are not done yet.
    pub tasks: usize,
    pub agents: &'a [&'a str],
    /// Whether the project's own checks (its test script, ...) run too.
    pub checks: bool,
    /// The user's own `--pty`: the agents' own programs open. There they act without asking, whatever
    /// their settings. With `checks`, the project can ask for that too.
    pub pty: bool,
}

impl Start<'_> {
    fn opens_programs(&self, settings: &BTreeMap<String, String>) -> bool {
        self.pty || (self.checks && settings.get("dashboard.mode").is_some_and(|m| m == "pty"))
    }
}

/// The entry for the project's npm settings among its checks.
const NPM_SETTINGS: &str = "npm settings (.npmrc)";

/// What the user said yes to, in one project.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct Allowed {
    /// The project's real path. The file name is only a hash of it.
    project: String,
    /// The settings as `forge config` names them: `claude.permissions` = `yolo`.
    settings: BTreeMap<String, String>,
    /// The project's checks: `npm test` = [`pretest: tsc`, `test: vitest run`].
    checks: BTreeMap<String, Vec<String>>,
}

impl Allowed {
    /// What the project says `key` is `now`, if the user has allowed that, or else the least.
    fn value(&self, now: &BTreeMap<String, String>, key: &str) -> String {
        let now = now.get(key).filter(|v| self.settings.get(key) == Some(v));
        now.map_or(least(key), String::as_str).to_string()
    }
}

/// Goes on when the user has allowed this project to start what `start` says, or says yes now. Fails
/// otherwise, and where nobody can be asked.
pub fn ask(project_root: &Path, start: &Start) -> anyhow::Result<()> {
    let state = read_state(project_root)?;
    let place = Place::of(project_root)?;
    let before = place.read();
    // Only what this command uses, because only that is shown, and only what is shown is allowed.
    let mut wanted = Allowed {
        project: place.project.clone(),
        settings: settings(&state),
        checks: BTreeMap::new(),
    };
    wanted.settings.retain(|key, _| match key.split_once('.') {
        Some(("dashboard", _)) => start.checks,
        Some((agent, _)) => start.agents.contains(&agent),
        None => false,
    });
    if start.checks {
        wanted.checks = checks(project_root, &detect_gates(project_root))?;
    }
    let mut text = String::new();
    if let Some(before) = &before {
        let changes = changes(before, &wanted);
        if changes.is_empty() {
            return Ok(());
        }
        text += "This project asks for something you have not allowed yet:\n";
        text += &changes;
    } else {
        text += "You have not allowed this project to start programs yet.\n";
    }
    text += &format!("  Project: {}\n", plain(&wanted.project, usize::MAX));
    text += &describe(&wanted, start);
    text += "A task is text that an agent follows, and a check is a program from this project.\n\
             Say yes only if you trust where the project comes from.\n";

    if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
        anyhow::bail!(
            "{text}Nothing was started. This is the user's decision: an AI tool shows them this and does not \
             run the next command for them.\nWhen you have looked at the project, allow it with:\n  \
             forge --project {} allow",
            shell_word(&wanted.project)
        );
    }
    eprint!("{text}Allow it? [y/N] ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if !matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
        anyhow::bail!("Nothing was started.");
    }
    let mut allowed = before.unwrap_or_default();
    allowed.project = wanted.project;
    allowed.settings.extend(wanted.settings);
    allowed.checks.extend(wanted.checks);
    place.write(&allowed)
}

/// `forge init`: the user makes this project here and now, so its agents are theirs. The folder may hold
/// checks from someone else. Those are not shown here, so the dashboard asks about them.
pub fn allow_new(project_root: &Path) -> anyhow::Result<()> {
    let place = Place::of(project_root)?;
    place.write(&Allowed {
        project: place.project.clone(),
        settings: settings(&read_state(project_root)?),
        checks: BTreeMap::new(),
    })
}

/// `forge allow`: the user's yes to everything the project asks for now. Returns what that is.
pub fn allow(project_root: &Path) -> anyhow::Result<String> {
    let state = read_state(project_root)?;
    let place = Place::of(project_root)?;
    let wanted = Allowed {
        project: place.project.clone(),
        settings: settings(&state),
        checks: checks(project_root, &detect_gates(project_root))?,
    };
    place.write(&wanted)?;
    let start = Start {
        tasks: open_tasks(project_root),
        agents: &AGENTS,
        checks: true,
        pty: false,
    };
    Ok(describe(&wanted, &start))
}

/// `forge allow --remove`: takes the yes back. `false` when there was none.
pub fn forget(project_root: &Path) -> anyhow::Result<bool> {
    let place = Place::of(project_root)?;
    match std::fs::remove_file(&place.file) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Whether the user has allowed this project anything.
pub fn is_allowed(project_root: &Path) -> bool {
    Place::of(project_root).is_ok_and(|place| place.read().is_some())
}

/// The auth mode and the permissions to start `agent` with. Fails in a project the user has not allowed:
/// whatever starts an agent asks here, so a task that appears after the question starts nothing.
pub fn agent_settings(project_root: &Path, agent: &str) -> anyhow::Result<(String, String)> {
    let (allowed, now) = allowed_and_now(project_root)?;
    let value = |name: &str| allowed.value(&now, &format!("{agent}.{name}"));
    Ok((value("auth"), value("permissions")))
}

/// Whether the project asks for the agents' own programs, and the user has allowed that.
pub fn pty_mode(project_root: &Path) -> bool {
    allowed_and_now(project_root)
        .is_ok_and(|(allowed, now)| allowed.value(&now, "dashboard.mode") == "pty")
}

/// What `state.json` says counts only as far as the user has allowed it: an agent, or a pull, can
/// change that file while forge runs.
fn allowed_and_now(project_root: &Path) -> anyhow::Result<(Allowed, BTreeMap<String, String>)> {
    let allowed = Place::of(project_root)?.read().ok_or_else(|| {
        anyhow::anyhow!("you have not allowed this project to start programs, see `forge allow`")
    })?;
    Ok((allowed, settings(&read_state(project_root)?)))
}

/// The user changed `key` with `forge config`. In a project they have allowed, that is a yes to it.
pub fn follow_config(project_root: &Path, key: &str, value: &str) -> anyhow::Result<()> {
    // Without a place for the yes there is none to change, and forge says so when it needs one.
    if let Ok(place) = Place::of(project_root)
        && let Some(mut allowed) = place.read()
    {
        allowed.settings.insert(key.into(), value.into());
        place.write(&allowed)?;
    }
    Ok(())
}

/// Whether `gates`, which are about to run, are those the user has allowed.
pub fn checks_allowed(project_root: &Path, gates: &[QualityGate]) -> bool {
    let Ok(Some(allowed)) = Place::of(project_root).map(|place| place.read()) else {
        return false;
    };
    let Ok(checks) = checks(project_root, gates) else {
        return false;
    };
    let now = Allowed {
        checks,
        ..Allowed::default()
    };
    changes(&allowed, &now).is_empty()
}

/// The number of tasks that are not done.
pub fn open_tasks(project_root: &Path) -> usize {
    let tasks = TaskManager::new(project_root.join(".forge")).list_tasks();
    tasks.map_or(0, |tasks| {
        let open = |status: &TaskStatus| *status != TaskStatus::Completed;
        tasks.iter().filter(|t| open(&t.status)).count()
    })
}

/// A state file that cannot be read must not mean fewer questions.
fn read_state(project_root: &Path) -> anyhow::Result<ForgeState> {
    let forge_dir = project_root.join(".forge");
    StateManager::new(&forge_dir).load().map_err(|e| {
        let file = forge_dir.join("state.json");
        anyhow::anyhow!("cannot read {}: {e}", file.display())
    })
}

/// The value of a setting that gives an agent, or the project, the least.
fn least(key: &str) -> &'static str {
    match key.rsplit('.').next() {
        Some("permissions") => "safe",
        Some("auth") => "subscription",
        _ => "piped",
    }
}

fn settings(state: &ForgeState) -> BTreeMap<String, String> {
    let mut all = BTreeMap::new();
    for agent in AGENTS {
        for (name, values) in [
            ("permissions", &state.agent_permissions),
            ("auth", &state.agent_auth),
        ] {
            let key = format!("{agent}.{name}");
            let value = values.get(agent).cloned();
            all.insert(key.clone(), value.unwrap_or_else(|| least(&key).into()));
        }
    }
    all.insert("dashboard.mode".into(), state.dashboard_mode.clone());
    all
}

/// The project's own checks, each with the scripts npm runs for it, and the project's npm settings:
/// those can name another shell for the scripts.
///
/// Fails when the npm settings cannot be listed. `detect_gates` names no npm check then, so the file has
/// changed since.
fn checks(
    project_root: &Path,
    gates: &[QualityGate],
) -> anyhow::Result<BTreeMap<String, Vec<String>>> {
    let scripts = crate::core::file_name::project_file(project_root, "package.json")
        .ok()
        .and_then(|file| std::fs::read_to_string(file).ok())
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .map(|package| package["scripts"].clone())
        .unwrap_or_default();
    let mut all = BTreeMap::new();
    for gate in gates {
        let mut parts = Vec::new();
        if gate.command == "npm" {
            let name = gate.args.iter().find(|a| *a != "run").cloned();
            let name = name.unwrap_or_default();
            for script in [format!("pre{name}"), name.clone(), format!("post{name}")] {
                let text = scripts[&script].as_str();
                parts.extend(text.map(|text| format!("{script}: {text}")));
            }
            let settings =
                npm_settings(project_root).map_err(|e| anyhow::anyhow!(".npmrc: {e}"))?;
            // Also when there are none: a file that goes away may have held scripts back.
            all.insert(NPM_SETTINGS.into(), settings);
        }
        let command = format!("{} {}", gate.command, gate.args.join(" "));
        all.insert(command, parts);
    }
    Ok(all)
}

/// One line for each setting or check that goes beyond what was allowed. Less is no question.
fn changes(before: &Allowed, now: &Allowed) -> String {
    let mut text = String::new();
    for (key, value) in &now.settings {
        let old = before.settings.get(key).map_or(least(key), String::as_str);
        if value != old && value != least(key) {
            text += &format!("  {key}: {} -> {}\n", plain(old, 40), plain(value, 40));
        }
    }
    for (command, parts) in &now.checks {
        let shown = plain(command, usize::MAX);
        match before.checks.get(command) {
            Some(old) if old == parts => {}
            None if command == NPM_SETTINGS && parts.is_empty() => {}
            Some(old) => {
                // `describe` shows the new one in full.
                let (old, new) = difference(&old.join(" | "), &parts.join(" | "));
                text += &format!("  {shown}: {old} -> {new}\n");
            }
            None => text += &format!("  new check: {shown}\n"),
        }
    }
    text
}

/// Both texts from shortly before the place where they part, so that a change far behind is seen.
fn difference(old: &str, new: &str) -> (String, String) {
    let same = old.chars().zip(new.chars()).take_while(|(a, b)| a == b);
    let skip = same.count().saturating_sub(40);
    let from = |text: &str| {
        let text: String = text.chars().skip(skip).collect();
        let dots = if skip > 0 { "..." } else { "" };
        format!("{dots}{}", plain(&text, 200))
    };
    (from(old), from(new))
}

fn describe(wanted: &Allowed, start: &Start) -> String {
    let mut text = format!("It would start:\n  {} open task(s), with\n", start.tasks);
    for agent in start.agents {
        let value = |name: &str| {
            let value = wanted.settings.get(&format!("{agent}.{name}"));
            plain(value.map_or("", String::as_str), 40)
        };
        let shown = if *agent == "gemini" { "agy" } else { agent };
        let (permissions, auth) = (value("permissions"), value("auth"));
        let permissions = if start.opens_programs(&wanted.settings) {
            "its own program, acts without asking you (pty)".to_string()
        } else if permissions == "yolo" {
            "permissions yolo, acts without asking you".to_string()
        } else if permissions == "safe" {
            "permissions safe, read-only".to_string()
        } else {
            format!("permissions {permissions}")
        };
        text += &format!("    {shown}: {permissions}, auth {auth}\n");
    }
    if start.checks {
        for (command, parts) in &wanted.checks {
            if command == NPM_SETTINGS && parts.is_empty() {
                continue;
            }
            text += &format!("  check: {}\n", plain(command, usize::MAX));
            for part in parts {
                text += &format!("      {}\n", plain(part, usize::MAX));
            }
        }
    }
    text
}

/// Text from the project for the terminal: no control characters, and not too long.
fn plain(text: &str, most: usize) -> String {
    let shown: String = text
        .chars()
        .take(most)
        .flat_map(char::escape_debug)
        .collect();
    let cut = if text.chars().count() > most {
        "..."
    } else {
        ""
    };
    shown.replace("\\'", "'").replace("\\\"", "\"") + cut
}

/// `text` as one word of a command the user can paste.
fn shell_word(text: &str) -> String {
    if text.chars().any(char::is_control) {
        "<path>".into()
    } else if cfg!(windows) {
        format!("\"{text}\"")
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

/// Where the yes for one project is kept.
struct Place {
    project: String,
    file: PathBuf,
}

impl Place {
    fn of(project_root: &Path) -> anyhow::Result<Self> {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .filter(|home| !home.is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!("HOME is not set, so forge cannot look up what you allowed")
            })?;
        // A volume that cannot resolve a path (some on Windows) still has an absolute one.
        let real = project_root
            .canonicalize()
            .or_else(|_| std::path::absolute(project_root))?;
        let project = real
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("{} is not valid text", real.display()))?
            .to_string();
        // FNV-1a. Two projects with one hash only take each other's place, as `read` compares the path.
        let hash = project.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, b| {
            (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        });
        let folder = Path::new(&home).join(".forge").join("allowed");
        // Where the project's own files could lie, they could hold the yes too.
        let exists = folder.ancestors().find_map(|f| f.canonicalize().ok());
        if exists.is_none_or(|f| f.starts_with(&real)) {
            anyhow::bail!(
                "forge keeps what you allow in {}, and that lies in this project. Use forge in a \
                 project below your home folder",
                folder.display()
            );
        }
        Ok(Self {
            project,
            file: folder.join(format!("{hash:016x}.json")),
        })
    }

    /// `None` when there is no yes for exactly this project, or none that can be read.
    fn read(&self) -> Option<Allowed> {
        // Only a file that forge wrote here, not a link to one elsewhere.
        let is_file = std::fs::symlink_metadata(&self.file).is_ok_and(|m| m.is_file());
        let text = is_file.then(|| std::fs::read_to_string(&self.file).ok())??;
        let allowed: Allowed = serde_json::from_str(&text).ok()?;
        (allowed.project == self.project).then_some(allowed)
    }

    fn write(&self, allowed: &Allowed) -> anyhow::Result<()> {
        if let Some(folder) = self.file.parent() {
            std::fs::create_dir_all(folder)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))?;
            }
        }
        write_atomic(
            &self.file,
            serde_json::to_string_pretty(allowed)?.as_bytes(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed(settings: &[(&str, &str)], checks: &[(&str, &str)]) -> Allowed {
        let map = |pairs: &[(&str, &str)]| {
            let owned = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string()));
            owned.collect::<BTreeMap<String, String>>()
        };
        let checks = map(checks).into_iter().map(|(k, v)| (k, vec![v]));
        Allowed {
            project: "/p".into(),
            settings: map(settings),
            checks: checks.collect(),
        }
    }

    #[test]
    fn only_more_than_before_is_a_question() {
        let before = allowed(
            &[
                ("claude.permissions", "yolo"),
                ("codex.auth", "subscription"),
            ],
            &[("npm test", "vitest run")],
        );
        assert_eq!(changes(&before, &before), "");

        let less = allowed(&[("claude.permissions", "safe")], &[]);
        assert_eq!(changes(&before, &less), "");

        let more = allowed(
            &[("claude.permissions", "yolo"), ("codex.auth", "api")],
            &[("npm test", "node other.js"), ("npm run lint", "eslint .")],
        );
        let text = changes(&before, &more);
        for line in [
            "codex.auth: subscription -> api",
            "npm test: vitest run -> node other.js",
            "new check: npm run lint",
        ] {
            assert!(text.contains(line), "{text}");
        }
        assert!(!text.contains("claude"), "{text}");
    }

    #[test]
    fn without_a_yes_there_are_no_settings_to_start_with() {
        let dir = tempfile::tempdir().unwrap();
        let forge_dir = dir.path().join(".forge");
        std::fs::create_dir(&forge_dir).unwrap();
        let state = ForgeState {
            dashboard_mode: "pty".into(),
            ..ForgeState::default()
        };
        StateManager::new(&forge_dir).save(&state).unwrap();
        let error = agent_settings(dir.path(), "claude").unwrap_err();
        assert!(error.to_string().contains("not allowed"), "{error}");
        assert!(!pty_mode(dir.path()) && !checks_allowed(dir.path(), &[]));
    }

    #[test]
    fn the_question_names_the_mode_that_the_yes_records() {
        let wanted = |mode: &str| allowed(&[("dashboard.mode", mode)], &[("a\u{1b}[2J", "b")]);
        let start = |checks, pty| Start {
            tasks: 1,
            agents: &["claude"],
            checks,
            pty,
        };
        let alone = "acts without asking";
        assert!(describe(&wanted("pty"), &start(true, false)).contains(alone));
        assert!(describe(&wanted("piped"), &start(false, true)).contains(alone));
        let text = describe(&wanted("piped"), &start(true, false));
        assert!(!text.contains(alone) && !text.contains('\u{1b}'), "{text}");
        // The end of a long script runs too, so it is shown.
        let long = "x".repeat(5000) + " the end";
        let text = describe(&allowed(&[], &[("npm test", &long)]), &start(true, false));
        assert!(text.contains("the end"), "{text}");
    }

    #[test]
    fn a_change_far_behind_is_shown() {
        let long = "a".repeat(900);
        let (old, new) = difference(&format!("{long} one"), &format!("{long} two"));
        assert!(
            old.ends_with(" one") && new.ends_with(" two"),
            "{old} {new}"
        );
    }

    #[test]
    fn npm_settings_that_choose_a_program_count() {
        // Two scripts are not the same as one that looks like both.
        let dir = tempfile::tempdir().unwrap();
        let checks_of = |scripts: &str| {
            let text = format!(r#"{{"scripts":{{{scripts}}}}}"#);
            std::fs::write(dir.path().join("package.json"), text).unwrap();
            checks(dir.path(), &detect_gates(dir.path())).unwrap()
        };
        let two = checks_of(r#""pretest":"a","test":"b""#);
        assert_ne!(two, checks_of(r#""test":"a && b""#));
        let before = checks_of(r#""test":"b""#);
        std::fs::write(dir.path().join(".npmrc"), "ignore-scripts=true").unwrap();
        let with = checks_of(r#""test":"b""#);
        let yes = |checks| Allowed {
            checks,
            ..Allowed::default()
        };
        // Settings that come are a question, and so are settings that go.
        assert_ne!(changes(&yes(before.clone()), &yes(with.clone())), "");
        assert_ne!(changes(&yes(with), &yes(before.clone())), "");
        assert_eq!(changes(&yes(before.clone()), &yes(before)), "");
    }

    #[test]
    fn a_setting_counts_only_when_it_was_allowed() {
        let key = "claude.permissions";
        let safe = allowed(&[(key, "safe")], &[]);
        let yolo = allowed(&[(key, "yolo")], &[]);
        assert_eq!(yolo.value(&yolo.settings, key), "yolo");
        assert_eq!(safe.value(&yolo.settings, key), "safe");
        assert_eq!(yolo.value(&safe.settings, key), "safe");
        assert_eq!(Allowed::default().value(&yolo.settings, key), "safe");
    }

    #[test]
    fn a_yes_is_for_one_path() {
        let dir = tempfile::tempdir().unwrap();
        let place = |project: &str| Place {
            project: project.into(),
            file: dir.path().join("one.json"),
        };
        place("/p").write(&allowed(&[], &[])).unwrap();
        assert!(place("/p").read().is_some());
        assert!(place("/other").read().is_none());
    }

    #[test]
    fn text_from_a_project_cannot_draw_on_the_terminal() {
        let text = plain("ok\u{1b}[2J\r\nfake: yes", 100);
        assert!(!text.contains(['\u{1b}', '\r', '\n']), "{text}");
        assert_eq!(plain("it's \"x\"", 100), "it's \"x\"");
        assert_eq!(plain("abcdef", 3), "abc...");
    }
}
