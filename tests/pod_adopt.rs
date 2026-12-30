//! §1.5 adoption acceptance matrix.
//!
//! These drive the REAL binary against a REAL tmux server, but never the operator's: every
//! invocation redirects all four destructive seams to a temp/private location —
//! `FORGE_POD_TMUX_SOCKET` (a private `-L` server), `FORGE_POD_JOURNAL_DIR`, `FORGE_POD_STATE_DIR`,
//! and `FORGE_POD_SHIM_PATH`. The live `~/.cosmux/state.json`, the live tmux server, and
//! `~/.local/bin/cosmux` are unreachable by construction, not by care.
//!
//! Skips cleanly when tmux is unavailable.

use std::path::{Path, PathBuf};
use std::process::Command;

mod common;

fn tmux_available() -> bool {
    Command::new("tmux")
        .arg("-V")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn path_without_cosmux() -> std::ffi::OsString {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs = std::env::split_paths(&path).filter(|dir| !dir.join("cosmux").exists());
    std::env::join_paths(dirs).unwrap()
}

/// A self-contained adoption world: private tmux socket + temp journal/store/shim, all cleaned up.
struct World {
    socket: String,
    root: PathBuf,
    journal_dir: PathBuf,
    store_dir: PathBuf,
    shim: PathBuf,
}

impl World {
    fn new(tag: &str) -> Self {
        let socket = format!("forge-adopt-{tag}-{}", std::process::id());
        let root = std::env::temp_dir().join(format!("forge-adopt-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let journal_dir = root.join("state");
        let store_dir = root.join("store");
        std::fs::create_dir_all(&journal_dir).unwrap();
        std::fs::create_dir_all(&store_dir).unwrap();
        let world = Self {
            socket,
            shim: root.join("bin").join("cosmux"),
            journal_dir,
            store_dir,
            root,
        };
        world.kill_server();
        world
    }

    fn tmux(&self, args: &[&str]) -> std::process::Output {
        let ask = || {
            Command::new("tmux")
                .arg("-L")
                .arg(&self.socket)
                .args(args)
                .output()
                .expect("tmux")
        };
        let mut out = ask();
        // A server that a test has just ended can still be on its way out.
        for _ in 0..20 {
            if !out.stderr.starts_with(b"server exited unexpectedly") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
            out = ask();
        }
        out
    }

    fn kill_server(&self) {
        let _ = self.tmux(&["kill-server"]);
    }

    /// Run `forge pod …` with every seam redirected into this world.
    fn forge(&self, args: &[&str]) -> (i32, String, String) {
        self.forge_env(args, &[])
    }

    fn forge_env(&self, args: &[&str], extra: &[(&str, &str)]) -> (i32, String, String) {
        let mut cmd = common::forge_std();
        cmd.arg("pod")
            .args(args)
            .env("FORGE_POD_TMUX_SOCKET", &self.socket)
            .env("FORGE_POD_JOURNAL_DIR", &self.journal_dir)
            .env("FORGE_POD_STATE_DIR", &self.store_dir)
            .env("FORGE_POD_SHIM_PATH", &self.shim)
            // Whoever runs these tests can have a cosmux of their own.
            .env("HOME", self.root.join("home"))
            .env("PATH", path_without_cosmux())
            .env("NO_COLOR", "1");
        for (k, v) in extra {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("run forge pod");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn make_session_with_cosmux_hooks(&self, name: &str, client_detached: bool) {
        self.tmux(&["new-session", "-d", "-s", name]);
        let pane_died = format!(
            "run-shell '/usr/bin/cosmux _pane-recover {name} >> /tmp/cosmux-{name}.log 2>&1'"
        );
        self.tmux(&["set-hook", "-t", name, "pane-died", &pane_died]);
        if client_detached {
            let detached = format!(
                "run-shell '/usr/bin/cosmux _after-detach {name} >> /tmp/cosmux-{name}.log 2>&1'"
            );
            self.tmux(&["set-hook", "-t", name, "client-detached", &detached]);
        }
    }

    fn make_foreign_session(&self, name: &str) {
        self.tmux(&["new-session", "-d", "-s", name]);
        self.tmux(&[
            "set-hook",
            "-t",
            name,
            "pane-died",
            "run-shell 'my-monitor.sh'",
        ]);
    }

    fn hook(&self, session: &str, name: &str) -> String {
        let out = self.tmux(&["show-options", "-t", session, name]);
        let line = String::from_utf8_lossy(&out.stdout);
        line.trim_end()
            .split_once("] ")
            .map(|(_, v)| v.to_string())
            .unwrap_or_default()
    }

    fn journal_state(&self) -> Option<String> {
        let raw = std::fs::read_to_string(self.journal_dir.join("pod-adoption.json")).ok()?;
        let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
        v.get("state").and_then(|s| s.as_str()).map(String::from)
    }

    fn journal_exists(&self) -> bool {
        self.journal_dir.join("pod-adoption.json").exists()
    }

    fn recoveries(&self) -> std::collections::BTreeMap<String, String> {
        let raw =
            std::fs::read_to_string(self.journal_dir.join("pod-adoption.json")).unwrap_or_default();
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);
        v.get("steps")
            .and_then(|s| s.get("recoveries"))
            .and_then(|r| r.as_object())
            .map(|o| {
                o.iter()
                    .map(|(k, val)| (k.clone(), val.as_str().unwrap_or("").to_string()))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn shim_present_and_exec(&self) -> bool {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(&self.shim)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }

    fn unadopt_script(&self) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/forge-pod-unadopt.sh")
    }

    /// Run the standalone script, optionally overriding the tmux socket (e.g. a dead one).
    fn run_script(&self, socket: &str) -> std::process::ExitStatus {
        Command::new("bash")
            .arg(self.unadopt_script())
            .env("FORGE_POD_TMUX_SOCKET", socket)
            .env("FORGE_POD_JOURNAL_DIR", &self.journal_dir)
            .env("FORGE_POD_SHIM_PATH", &self.shim)
            .status()
            .expect("run unadopt script")
    }

    fn backup_exists(&self) -> bool {
        self.journal_dir.join("pod-adoption.hooks").exists()
    }

    fn backup_path(&self) -> PathBuf {
        self.journal_dir.join("pod-adoption.hooks")
    }

    fn journal_path(&self) -> PathBuf {
        self.journal_dir.join("pod-adoption.json")
    }

    /// Write a pod record into the store so `state::pod` returns it and recovery actually
    /// enumerates (instead of early-returning). The pane binds a `.forge` `task:` and points at
    /// `pane_cwd`, so a recovery logs a `PaneRecovered` event there — the observable that proves
    /// enumeration reached the pane through the private socket.
    fn seed_pod_record(
        &self,
        name: &str,
        window: &str,
        pane_cwd: &Path,
        command: &str,
        task: &str,
    ) {
        let json = serde_json::json!({
            "pods": {
                name: {
                    "status": "running",
                    "started_at": "2026-07-19T00:00:00Z",
                    "source_path": format!("/tmp/{name}.yaml"),
                    "windows": [{
                        "name": window,
                        "panes": [{
                            "index": 0,
                            "cwd": pane_cwd.display().to_string(),
                            "command": command,
                            "task": task,
                        }]
                    }],
                    "on_pane_dead": [],
                    "after_detach": []
                }
            }
        });
        std::fs::write(
            self.store_dir.join("state.json"),
            serde_json::to_string_pretty(&json).unwrap(),
        )
        .unwrap();
    }

    /// Create a session on the private socket with one pane that dies (remain-on-exit keeps it as a
    /// dead pane). Polls until tmux reports `pane_dead=1`.
    fn make_session_with_dead_pane(&self, name: &str, window: &str) {
        self.tmux(&["new-session", "-d", "-s", name, "-n", window]);
        self.tmux(&["set-option", "-t", name, "remain-on-exit", "on"]);
        // Kill the pane's process so it becomes a dead pane.
        self.tmux(&[
            "respawn-pane",
            "-k",
            "-t",
            &format!("{name}:{window}"),
            "false",
        ]);
        for _ in 0..200 {
            let out = self.tmux(&["list-panes", "-t", name, "-s", "-F", "#{pane_dead}"]);
            if String::from_utf8_lossy(&out.stdout)
                .lines()
                .any(|l| l == "1")
            {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let now = self.tmux(&["list-panes", "-a"]);
        panic!("no dead pane in session '{name}': {now:?}");
    }
}

impl Drop for World {
    fn drop(&mut self) {
        self.kill_server();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn adopt_rebinds_cosmux_hooks_installs_shim_and_reaches_terminal() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    let w = World::new("full");
    w.make_session_with_cosmux_hooks("alpha", false);
    w.make_session_with_cosmux_hooks("beta", true);
    w.make_foreign_session("gamma");

    let (code, out, err) = w.forge(&["adopt"]);
    assert_eq!(code, 0, "adopt failed: {out}{err}");

    // cosmux hooks are now forge's; the foreign hook is untouched.
    assert!(
        w.hook("alpha", "pane-died").contains("pod _pane-recover"),
        "{}",
        w.hook("alpha", "pane-died")
    );
    assert!(w.hook("beta", "pane-died").contains("pod _pane-recover"));
    assert!(
        w.hook("beta", "client-detached")
            .contains("pod _after-detach")
    );
    // tmux may re-quote on readback, so assert the invariant, not the byte string: the foreign
    // hook still points at its own script and was never rebound to forge.
    let gamma = w.hook("gamma", "pane-died");
    assert!(
        gamma.contains("my-monitor.sh"),
        "foreign hook lost: {gamma}"
    );
    assert!(
        !gamma.contains("_pane-recover"),
        "a foreign hook must never be rebound: {gamma}"
    );

    assert!(
        w.shim_present_and_exec(),
        "shim must be installed and executable"
    );
    assert_eq!(w.journal_state().as_deref(), Some("adopted"));

    // Idempotent: a second adopt is a no-op success.
    let (code, out, _) = w.forge(&["adopt"]);
    assert_eq!(code, 0);
    assert!(out.contains("already adopted"), "{out}");
}

#[test]
fn standalone_script_restores_hooks_removes_shim_and_clears_the_journal() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    let w = World::new("script");
    w.make_session_with_cosmux_hooks("alpha", true);
    assert_eq!(w.forge(&["adopt"]).0, 0);
    assert!(w.hook("alpha", "pane-died").contains("pod _pane-recover"));

    // Roll back with the STANDALONE script — no forge binary involved.
    let status = Command::new("bash")
        .arg(w.unadopt_script())
        .env("FORGE_POD_TMUX_SOCKET", &w.socket)
        .env("FORGE_POD_JOURNAL_DIR", &w.journal_dir)
        .env("FORGE_POD_SHIM_PATH", &w.shim)
        .status()
        .expect("run unadopt script");
    assert!(status.success(), "standalone rollback failed");

    // The exact captured original is back — cosmux-owned, not forge.
    let restored = w.hook("alpha", "pane-died");
    assert!(
        restored.contains("/usr/bin/cosmux _pane-recover"),
        "{restored}"
    );
    assert!(!restored.contains("pod _pane-recover"), "{restored}");
    assert!(
        w.hook("alpha", "client-detached")
            .contains("/usr/bin/cosmux _after-detach")
    );
    assert!(!w.shim.exists(), "shim must be removed");
    assert!(!w.journal_exists(), "journal must be cleared → unadopted");
}

#[test]
fn standalone_script_rolls_back_via_the_perl_lock_path_the_macos_mechanism() {
    // macOS ships no flock(1); the script must lock via perl flock(2)
    // instead. FORGE_POD_LOCK_MECH=perl forces that path so it is exercised on THIS Linux host —
    // proving the re-exec-and-inherit-locked-fd mechanism completes an identical rollback (same lock
    // file, blocking acquire, RMW under lock) rather than relying solely on macOS CI to catch a break.
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    let w = World::new("perllock");
    w.make_session_with_cosmux_hooks("alpha", true);
    assert_eq!(w.forge(&["adopt"]).0, 0);
    assert!(w.hook("alpha", "pane-died").contains("pod _pane-recover"));

    let status = Command::new("bash")
        .arg(w.unadopt_script())
        .env("FORGE_POD_LOCK_MECH", "perl")
        .env("FORGE_POD_TMUX_SOCKET", &w.socket)
        .env("FORGE_POD_JOURNAL_DIR", &w.journal_dir)
        .env("FORGE_POD_SHIM_PATH", &w.shim)
        .status()
        .expect("run unadopt script (perl lock path)");
    assert!(status.success(), "perl-lock-path rollback failed");

    let restored = w.hook("alpha", "pane-died");
    assert!(
        restored.contains("/usr/bin/cosmux _pane-recover"),
        "{restored}"
    );
    assert!(!restored.contains("pod _pane-recover"), "{restored}");
    assert!(!w.shim.exists(), "shim must be removed");
    assert!(!w.journal_exists(), "journal must be cleared → unadopted");
}

#[test]
fn forge_unadopt_is_equivalent_to_the_script() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    let w = World::new("unadopt");
    w.make_session_with_cosmux_hooks("solo", false);
    assert_eq!(w.forge(&["adopt"]).0, 0);
    let (code, out, err) = w.forge(&["unadopt"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(
        w.hook("solo", "pane-died")
            .contains("/usr/bin/cosmux _pane-recover")
    );
    assert!(!w.journal_exists());
    assert!(!w.shim.exists());
}

/// A file's text, also when its permissions keep the user from reading it. They stay.
fn text_of(path: &Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    let before = std::fs::metadata(path).unwrap().permissions();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let text = std::fs::read_to_string(path).unwrap();
    std::fs::set_permissions(path, before).unwrap();
    text
}

const OWN: &str = "#!/bin/sh\necho my own cosmux\n";

impl World {
    /// A cosmux of the user's where the shim goes.
    fn put_own(&self, text: &str, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(self.shim.parent().unwrap()).unwrap();
        std::fs::remove_file(&self.shim).ok();
        std::fs::write(&self.shim, text).unwrap();
        std::fs::set_permissions(&self.shim, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn kept(&self) -> PathBuf {
        self.shim.with_file_name("cosmux.before-forge")
    }

    /// Both ways back, and what they say.
    fn roll_back(&self, by_script: bool) -> (bool, String) {
        if !by_script {
            let (code, out, err) = self.forge(&["unadopt"]);
            return (code == 0, out + &err);
        }
        let out = Command::new("bash")
            .arg(self.unadopt_script())
            .env("FORGE_POD_TMUX_SOCKET", &self.socket)
            .env("FORGE_POD_JOURNAL_DIR", &self.journal_dir)
            .env("FORGE_POD_SHIM_PATH", &self.shim)
            .output()
            .expect("run unadopt script");
        let said = [out.stdout, out.stderr].concat();
        (
            out.status.success(),
            String::from_utf8_lossy(&said).into_owned(),
        )
    }
}

/// cosmux itself, a script or a link of the user's stands where the shim goes. It waits beside it and
/// comes back byte for byte, whichever way the adoption is rolled back.
#[test]
fn a_cosmux_that_was_there_comes_back() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    use std::os::unix::fs::{PermissionsExt, symlink};
    for (tag, link, mode) in [
        ("run", false, 0o755),
        ("plain", false, 0o644),
        // A program that can be started and not read.
        ("unread", false, 0o111),
        ("link", true, 0o644),
    ] {
        for by_script in [false, true] {
            let w = World::new(&format!("own-{tag}-{by_script}"));
            w.make_session_with_cosmux_hooks("solo", false);
            w.put_own(OWN, mode);
            if link {
                let real = w.root.join("real-cosmux");
                std::fs::rename(&w.shim, &real).unwrap();
                symlink(&real, &w.shim).unwrap();
            }

            let (code, out, err) = w.forge(&["adopt"]);
            assert_eq!(code, 0, "{tag}: {out}{err}");
            assert!(out.contains("cosmux.before-forge"), "{tag}: {out}");
            assert_eq!(text_of(&w.kept()), OWN, "{tag}");
            let shim = std::fs::read_to_string(&w.shim).unwrap();
            assert!(shim.contains("forge pod adoption shim"), "{tag}: {shim}");
            assert!(w.shim_present_and_exec() && !w.shim.is_symlink(), "{tag}");

            let (works, said) = w.roll_back(by_script);
            assert!(works, "{tag}: {said}");
            assert_eq!(text_of(&w.shim), OWN, "{tag}");
            assert_eq!(w.shim.is_symlink(), link, "{tag}");
            let now = std::fs::metadata(&w.shim).unwrap().permissions().mode();
            assert_eq!(now & 0o777, mode, "{tag}");
            assert!(!w.kept().exists(), "{tag}");
        }
    }
}

/// Somebody installs cosmux again while forge has the store: the rollback takes nothing of it away. The
/// older one stays beside it, and a later adoption leaves it there.
#[test]
fn a_cosmux_that_came_later_stays() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    // forge knows its script by the second line, not by the first.
    let later = "# forge pod adoption shim\necho a newer cosmux\n";
    for by_script in [false, true] {
        let w = World::new(&format!("later-{by_script}"));
        w.make_session_with_cosmux_hooks("solo", false);
        w.put_own(OWN, 0o755);
        assert_eq!(w.forge(&["adopt"]).0, 0);
        w.put_own(later, 0o755);
        let (works, said) = w.roll_back(by_script);
        assert!(works && said.contains("stays"), "{said}");
        assert!(!said.contains("shim removed"), "{said}");
        assert_eq!(text_of(&w.shim), later);
        assert_eq!(text_of(&w.kept()), OWN);

        // Both places are taken now, so the next adoption stops and touches neither.
        let (code, out, err) = w.forge(&["adopt"]);
        assert_ne!(code, 0, "{out}");
        assert!(err.contains("Move one of them away"), "{err}");
        assert_eq!(w.forge(&["adopt", "--abort"]).0, 0);
        assert_eq!(text_of(&w.shim), later);
        assert_eq!(text_of(&w.kept()), OWN);

        // The newer one is moved away. This adoption puts nothing aside, so it brings nothing back.
        std::fs::remove_file(&w.shim).unwrap();
        assert_eq!(w.forge(&["adopt"]).0, 0);
        assert!(w.shim_present_and_exec());
        let (works, said) = w.roll_back(by_script);
        assert!(works, "{said}");
        assert!(!w.shim.exists() && text_of(&w.kept()) == OWN);
    }
}

/// Up to v1.9.1 the shim was written through a link of the user's. The link leads to forge's script, so
/// it goes, as it did then.
#[test]
fn an_old_link_to_the_shim_goes() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    for by_script in [false, true] {
        let w = World::new(&format!("oldlink-{by_script}"));
        w.make_session_with_cosmux_hooks("solo", false);
        assert_eq!(w.forge(&["adopt"]).0, 0);
        let behind = w.root.join("notes.sh");
        std::fs::rename(&w.shim, &behind).unwrap();
        std::os::unix::fs::symlink(&behind, &w.shim).unwrap();
        let (works, said) = w.roll_back(by_script);
        assert!(works && said.contains("file"), "{said}");
        assert!(!w.shim.is_symlink() && behind.exists(), "{said}");
    }
}

/// What cannot be read can be the shim or not. The rollback stops, keeps its records and goes on when
/// the file can be read.
#[test]
fn a_shim_that_cannot_be_read_stops_the_rollback_and_loses_nothing() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let mode = |w: &World, mode| {
        std::fs::set_permissions(&w.shim, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    for by_script in [false, true] {
        let w = World::new(&format!("unread-{by_script}"));
        w.make_session_with_cosmux_hooks("solo", false);
        w.put_own(OWN, 0o755);
        assert_eq!(w.forge(&["adopt"]).0, 0);
        mode(&w, 0o111);
        if std::fs::read(&w.shim).is_ok() {
            eprintln!("SKIP: this user can read everything");
            return;
        }
        let (works, said) = w.roll_back(by_script);
        assert!(!works && said.contains("cannot be read"), "{said}");
        assert!(w.journal_exists() && w.kept().exists());
        mode(&w, 0o755);
        let (works, said) = w.roll_back(by_script);
        assert!(works && !w.journal_exists(), "{said}");
        assert_eq!(text_of(&w.shim), OWN);
    }
}

/// The script rolls the adoption back while forge is in the middle of it. Then forge stops there.
#[test]
fn an_adoption_that_was_rolled_back_meanwhile_stops() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    let w = World::new("meanwhile");
    w.make_session_with_cosmux_hooks("solo", false);
    w.put_own(OWN, 0o755);
    std::thread::scope(|scope| {
        let stop = [("FORGE_POD_ADOPT_FAIL_AT", "shim/after-pending:wait")];
        let world = &w;
        let adopt = scope.spawn(move || world.forge_env(&["adopt"], &stop));
        for _ in 0..500 {
            if w.journal_dir.join("waits").exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let (works, said) = w.roll_back(true);
        std::fs::write(w.journal_dir.join("go"), "").unwrap();
        assert!(works, "{said}");
        let (code, out, err) = adopt.join().unwrap();
        assert_ne!(code, 0, "{out}{err}");
        assert!(err.contains("rolled back in the meantime"), "{out}{err}");
    });
    assert_eq!(text_of(&w.shim), OWN);
    assert!(!w.kept().exists() && !w.journal_exists());
    assert!(w.hook("solo", "pane-died").contains("/usr/bin/cosmux"));
}

/// An adoption that stops at any point of the shim's step can go on or be rolled back, and the user's
/// cosmux is there afterwards.
#[test]
fn a_crash_around_the_shim_never_loses_the_cosmux_that_was_there() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    for marker in [
        "shim/before-pending",
        "shim/after-pending",
        "shim/after-kept",
        "shim/after-side-effect",
        "shim/after-complete",
    ] {
        for (resumes, by_script) in [(true, false), (false, false), (false, true)] {
            let tag = format!("{}-{resumes}-{by_script}", marker.replace('/', "-"));
            let w = World::new(&format!("own-{tag}"));
            w.make_session_with_cosmux_hooks("node", false);
            w.put_own(OWN, 0o755);
            let stop = [("FORGE_POD_ADOPT_FAIL_AT", marker)];
            assert_ne!(w.forge_env(&["adopt"], &stop).0, 0, "{tag}");
            if resumes {
                let (code, out, err) = w.forge(&["adopt"]);
                assert_eq!(code, 0, "{tag}: {out}{err}");
                assert!(w.shim_present_and_exec(), "{tag}");
                assert_eq!(text_of(&w.kept()), OWN, "{tag}");
            }
            let (works, said) = w.roll_back(by_script);
            assert!(works, "{tag}: {said}");
            assert_eq!(text_of(&w.shim), OWN, "{tag}: {said}");
            assert!(!w.kept().exists() && !w.journal_exists(), "{tag}");
        }
    }
}

#[test]
fn a_crash_at_every_sub_point_resumes_to_a_single_writer() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    // One marker per (step × sub-point) the ledger distinguishes, plus the terminal boundary.
    let markers = [
        "shim/before-pending",
        "shim/after-pending",
        "shim/after-side-effect",
        "shim/after-complete",
        "hooks:node/before-pending",
        "hooks:node/after-pending",
        "hooks:node/after-side-effect",
        "hooks:node/after-complete",
        "terminal/before",
        "terminal/after",
    ];

    for marker in markers {
        let w = World::new(&format!("crash-{}", marker.replace(['/', ':'], "-")));
        w.make_session_with_cosmux_hooks("node", false);

        // Crash exactly at the marker. Disk is left in whatever durable state that implies.
        let (code, _out, _err) = w.forge_env(&["adopt"], &[("FORGE_POD_ADOPT_FAIL_AT", marker)]);
        assert_ne!(code, 0, "marker {marker}: injected crash must fail the run");
        // `terminal/after` fires AFTER the commit write, so the journal is legitimately `adopted`
        // by then; every earlier marker must not have committed.
        if marker != "terminal/after" {
            assert_ne!(
                w.journal_state().as_deref(),
                Some("adopted"),
                "marker {marker}: must not have committed"
            );
        }

        // Resume with no injection — must converge to a single authorized writer.
        let (code, out, err) = w.forge(&["adopt"]);
        assert_eq!(code, 0, "marker {marker}: resume failed: {out}{err}");
        assert_eq!(
            w.journal_state().as_deref(),
            Some("adopted"),
            "marker {marker}: resume did not reach terminal"
        );
        assert!(
            w.shim_present_and_exec(),
            "marker {marker}: shim missing after resume"
        );
        assert!(
            w.hook("node", "pane-died").contains("pod _pane-recover"),
            "marker {marker}: hook not rebound after resume"
        );
    }
}

#[test]
fn a_pane_death_during_adopting_defers_then_drains_on_resume() {
    // The round-7 C3 leg: a pane-died hook firing mid-adoption records a DURABLE recovery intent
    // (it has no authority yet), and the adopt drain executes it before the terminal commit. This
    // is the only test that runs `drain_recoveries` + the real deferring `_pane-recover` path.
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    let w = World::new("drain");
    w.make_session_with_cosmux_hooks("node", false);

    // Stop at `adopting` with shim + hooks complete and no recoveries yet.
    let (code, _, _) = w.forge_env(
        &["adopt"],
        &[("FORGE_POD_ADOPT_FAIL_AT", "terminal/before")],
    );
    assert_ne!(code, 0);
    assert_eq!(w.journal_state().as_deref(), Some("adopting"));

    // A pane dies now (AFTER adopt cleared preflight — a dead pane before adopt would refuse it):
    // seed the store record + a `.forge` project so the drain ENUMERATES and logs a PaneRecovered
    // event, and kill a pane in the live private-socket session so there is a real dead pane to find.
    let proj = w.root.join("node-proj");
    std::fs::create_dir_all(proj.join(".forge")).unwrap();
    w.seed_pod_record("node", "main", &proj, "sleep 300", "T-1");
    // Recreate `node` with a `main` window carrying a dead pane (the earlier session had a different
    // window name); the store record's window/pane must match for enumeration to map it.
    // A tmux server ends with its last session, and a new session could still meet the one that ends.
    w.tmux(&["new-session", "-d", "-s", "keeps-the-server"]);
    w.tmux(&["kill-session", "-t", "node"]);
    w.make_session_with_dead_pane("node", "main");

    // The tmux hook runs `forge pod _pane-recover node`, which defers because authority is Adopting.
    let (code, out, err) = w.forge(&["_pane-recover", "node"]);
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(
        w.recoveries().get("node").map(String::as_str),
        Some("pending"),
        "a deferred recovery must be durable in the journal: {:?}",
        w.recoveries()
    );

    // Resume: the drain executes the recovery, flips it complete, then commits.
    let (code, out, err) = w.forge(&["adopt"]);
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(w.journal_state().as_deref(), Some("adopted"));
    assert_eq!(
        w.recoveries().get("node").map(String::as_str),
        Some("complete"),
        "the deferred recovery must complete before the terminal commit"
    );
    // The proof that enumeration actually ran through the PRIVATE socket (not the operator's server,
    // and not an early-return): the dead pane was recovered and logged its event.
    let events =
        std::fs::read_to_string(proj.join(".forge").join("events.jsonl")).unwrap_or_default();
    assert!(
        events.contains("pane_recovered"),
        "the drain must enumerate the dead pane via the private socket and recover it; \
         events.jsonl: {events:?}"
    );
}

#[test]
fn repair_rolls_a_corrupt_journal_back_to_unadopted() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    let w = World::new("repair");
    w.make_session_with_cosmux_hooks("node", false);
    assert_eq!(w.forge(&["adopt"]).0, 0);

    // Corrupt the journal → authority freezes into recovery.
    std::fs::write(w.journal_dir.join("pod-adoption.json"), "{ truncated").unwrap();
    let (code, out, _) = w.forge(&["adopt"]);
    assert_ne!(
        code, 0,
        "a corrupt journal must refuse a plain adopt: {out}"
    );

    // --repair reconciles deterministically back to unadopted.
    let (code, out, err) = w.forge(&["adopt", "--repair"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(!w.journal_exists(), "repair must clear the journal");
    assert!(!w.shim.exists(), "repair must remove the shim");
    assert!(
        w.hook("node", "pane-died").contains("/usr/bin/cosmux"),
        "repair must restore the cosmux hook"
    );
}

#[test]
fn standalone_script_fails_closed_on_a_dead_socket_preserving_everything() {
    // regate-15 P1-2: Codex reproduced success-with-zero-hooks-restored on a dead socket — the
    // `|| true` swallowed every set-hook failure, then the script deleted shim+backup+journal and
    // exited 0. The cure: a restore that cannot be verified preserves state and exits nonzero.
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    let w = World::new("failclosed");
    w.make_session_with_cosmux_hooks("node", true);
    assert_eq!(w.forge(&["adopt"]).0, 0);
    assert!(w.hook("node", "pane-died").contains("pod _pane-recover"));

    // Roll back pointed at a DEAD socket — the sessions are unreachable there.
    let dead = format!("forge-dead-{}-{}", std::process::id(), "nonexistent");
    let status = w.run_script(&dead);
    assert!(
        !status.success(),
        "a rollback that could not verify any hook must exit nonzero"
    );
    // Nothing may have been deleted — the real sessions still carry forge hooks.
    assert!(
        w.journal_exists(),
        "journal must be preserved on a failed restore"
    );
    assert!(w.backup_exists(), "hook backup must be preserved");
    assert!(w.shim.exists(), "shim must be preserved");
    // And the journal must be frozen (`unadopting`), never left `adopted` (P1-1).
    assert_eq!(w.journal_state().as_deref(), Some("unadopting"));

    // The real session is untouched — still forge-owned, so a retry against the LIVE socket works.
    assert!(w.hook("node", "pane-died").contains("pod _pane-recover"));
    let status = w.run_script(&w.socket);
    assert!(
        status.success(),
        "retry against the live socket must complete"
    );
    assert!(!w.journal_exists());
    assert!(w.hook("node", "pane-died").contains("/usr/bin/cosmux"));
}

#[test]
fn script_fails_closed_when_the_backup_is_absent_or_truncated_for_recorded_hooks() {
    // regate-15 P1-4: Codex reproduced exit=0 with journal+shim gone while the live pane-died hook
    // was still `forge pod _pane-recover`, because an absent/truncated backup was read as
    // zero-hooks-to-restore. The journal's steps.hooks records what was rebound; every recorded
    // session must verify non-forge by live readback before anything is deleted.
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }

    // (a) ABSENT backup.
    let w = World::new("nobackup");
    w.make_session_with_cosmux_hooks("node", false);
    assert_eq!(w.forge(&["adopt"]).0, 0);
    assert!(w.hook("node", "pane-died").contains("pod _pane-recover"));
    std::fs::remove_file(w.backup_path()).unwrap(); // the backup is gone
    let status = w.run_script(&w.socket);
    assert!(
        !status.success(),
        "an absent backup for a recorded hook must fail closed, not claim success"
    );
    assert!(w.journal_exists(), "journal preserved");
    assert!(w.shim.exists(), "shim preserved");
    assert!(
        w.hook("node", "pane-died").contains("pod _pane-recover"),
        "the live hook is still forge-owned — the script must not have claimed success"
    );

    // (b) TRUNCATED backup — recorded `node` missing from the TSV.
    let w2 = World::new("truncbackup");
    w2.make_session_with_cosmux_hooks("node", false);
    assert_eq!(w2.forge(&["adopt"]).0, 0);
    std::fs::write(w2.backup_path(), "").unwrap(); // truncated to empty
    let status = w2.run_script(&w2.socket);
    assert!(!status.success(), "a truncated backup must fail closed");
    assert!(w2.journal_exists());
    assert!(w2.shim.exists());
    assert!(w2.hook("node", "pane-died").contains("pod _pane-recover"));

    // (c) TRUNCATED journal — cannot know what was rebound → fail closed, don't touch it.
    let w3 = World::new("truncjournal");
    w3.make_session_with_cosmux_hooks("node", false);
    assert_eq!(w3.forge(&["adopt"]).0, 0);
    std::fs::write(w3.journal_path(), "{ \"schema\": 1, \"sta").unwrap();
    let status = w3.run_script(&w3.socket);
    assert!(!status.success(), "a truncated journal must fail closed");
    assert!(
        w3.journal_exists(),
        "a truncated journal must be preserved, not deleted"
    );
    assert!(w3.shim.exists());

    // (d) LATE-truncated journal (regate-15 round-2 P1): the Codex shape — all tokens present, a
    // recorded session extractable, but the final top-level brace is MISSING. A grep/awk gate
    // accepted this and deleted a malformed authority journal; real JSON parsing must reject it.
    let w4 = World::new("latetrunc");
    w4.make_session_with_cosmux_hooks("node", false);
    assert_eq!(w4.forge(&["adopt"]).0, 0);
    let good = std::fs::read_to_string(w4.journal_path()).unwrap();
    let malformed = good.trim_end().trim_end_matches('}'); // drop the closing brace, keep the tokens
    assert!(
        malformed.contains("\"state\"")
            && malformed.contains("\"hooks\"")
            && malformed.contains("node")
    );
    std::fs::write(w4.journal_path(), malformed).unwrap();
    let status = w4.run_script(&w4.socket);
    assert!(
        !status.success(),
        "a late-truncated (missing-final-brace) journal must fail JSON validation, not delete"
    );
    assert!(
        w4.journal_exists(),
        "malformed authority journal must be preserved"
    );
    assert!(w4.shim.exists(), "shim must be preserved");
    assert!(
        w4.hook("node", "pane-died").contains("pod _pane-recover"),
        "the live hook must be untouched — no false success"
    );
}

#[test]
fn freeze_takes_effect_before_any_set_hook_on_split_line_valid_json() {
    // regate-15 round-3 P1: the last sed shortcut. A VALID journal whose `state` key and value
    // straddle two lines passed JSON validation but defeated the line-oriented sed freeze, so hooks
    // rolled back while the journal still read `adopted` (dual-writer). The freeze now uses the same
    // json parser; this asserts the OBSERVED state at the moment `tmux set-hook` runs is
    // `unadopting`, never `adopted`. Uses a fake tmux (Codex's instrument) to capture that moment.
    let root = std::env::temp_dir().join(format!("forge-freeze-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let state_dir = root.join("state");
    let bin = root.join("bin");
    std::fs::create_dir_all(&state_dir).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let journal = state_dir.join("pod-adoption.json");
    let observed = state_dir.join("observed-state.txt");
    let shim = root.join("cosmux");
    std::fs::write(&shim, "shim\n").unwrap();

    // Valid schema-v1 JSON with `state` split across two lines.
    let adopted = "{\n  \"schema\": 1,\n  \"state\":\n    \"adopted\",\n  \"steps\": {\n    \"shim\": \"complete\",\n    \"hooks\": {\n      \"node\": \"complete\"\n    },\n    \"recoveries\": {}\n  },\n  \"ts\": \"t\",\n  \"by\": \"forge\"\n}\n";
    let write_state = || {
        std::fs::write(&journal, adopted).unwrap();
        std::fs::write(
            state_dir.join("pod-adoption.hooks"),
            "node\tpane-died\t/usr/bin/cosmux _pane-recover node\n",
        )
        .unwrap();
    };
    write_state();

    // Fake tmux: on set-hook it records the journal's CURRENT state (the observed moment);
    // show-options prints forge's hook before that and one of cosmux after it, so the restore "verifies".
    let fake = bin.join("tmux");
    std::fs::write(
        &fake,
        format!(
            "#!/usr/bin/env bash\ncase \" $* \" in\n  *' set-hook '*) python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))[\"state\"])' '{}' >> '{}' 2>/dev/null; exit 0 ;;\n  *' list-sessions '*) echo '$1 node'; exit 0 ;;\n  *' list-windows '*) echo '@1'; exit 0 ;;\n  *' show-options '*) [ -z \"$NO_ANSWER\" ] || {{ echo 'server exited' >&2; exit 1; }}; if [ -s '{}' ]; then echo 'pane-died[0] /usr/bin/cosmux _pane-recover node'; else echo 'pane-died[0] /x/forge pod _pane-recover node'; fi; exit 0 ;;\nesac\nexit 0\n",
            journal.display(),
            observed.display(),
            observed.display()
        ),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&fake).unwrap().permissions();
    use std::os::unix::fs::PermissionsExt;
    perms.set_mode(0o755);
    std::fs::set_permissions(&fake, perms).unwrap();

    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/forge-pod-unadopt.sh");
    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let run = |no_answer: &str| {
        Command::new("bash")
            .arg(&script)
            .env("PATH", &path_env)
            .env("FORGE_POD_JOURNAL_DIR", &state_dir)
            .env("FORGE_POD_SHIM_PATH", &shim)
            .env("FORGE_POD_TMUX_SOCKET", "fake")
            .env("NO_ANSWER", no_answer)
            .status()
            .expect("run script")
    };
    let status = run("");

    let observed_state = std::fs::read_to_string(&observed).unwrap_or_default();
    assert!(
        observed_state.contains("unadopting"),
        "the journal must read `unadopting` when set-hook runs, got: {observed_state:?}"
    );
    assert!(
        !observed_state.contains("adopted"),
        "authority must be frozen before any hook is touched — no `adopted` during set-hook"
    );
    assert!(status.success(), "a valid journal must still roll back");

    // A tmux that cannot show the hook afterwards proves nothing: not done, nothing deleted.
    write_state();
    std::fs::write(&shim, "shim\n").unwrap();
    assert!(!run("1").success());
    assert!(journal.exists() && shim.exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn drain_on_an_unreachable_server_fails_loud_not_silently_complete() {
    // regate round-2 A: a CONFIRMED-absent session (server up, session gone) is benign, but an
    // UNREACHABLE server must surface — not be collapsed to "gone" and let the recovery no-op.
    // Reach `adopting` with a pending recovery, then kill the server and resume: the drain must
    // error (adopt exits nonzero, journal stays `adopting`), never reach terminal `adopted`.
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    let w = World::new("deadserver");
    w.make_session_with_cosmux_hooks("node", false);
    let proj = w.root.join("node-proj");
    std::fs::create_dir_all(proj.join(".forge")).unwrap();
    w.seed_pod_record("node", "main", &proj, "sleep 300", "T-1");

    let (code, _, _) = w.forge_env(
        &["adopt"],
        &[("FORGE_POD_ADOPT_FAIL_AT", "terminal/before")],
    );
    assert_ne!(code, 0);
    assert_eq!(w.journal_state().as_deref(), Some("adopting"));
    let (code, out, err) = w.forge(&["_pane-recover", "node"]);
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(
        w.recoveries().get("node").map(String::as_str),
        Some("pending")
    );

    // Kill the private server — the socket now refers to an unreachable server.
    w.kill_server();

    let (code, out, err) = w.forge(&["adopt"]);
    assert_ne!(
        code, 0,
        "resume against an unreachable server must fail loud, not exit 0: {out}{err}"
    );
    assert_ne!(
        w.journal_state().as_deref(),
        Some("adopted"),
        "an unreachable-server recovery must NOT reach terminal — it silently completed"
    );
    assert_eq!(
        w.recoveries().get("node").map(String::as_str),
        Some("pending"),
        "the recovery must remain pending (unresolved), not be marked complete"
    );
}

#[test]
fn repair_freezes_authority_before_restoring_hooks() {
    // regate-15 P1-1: `--repair` on an `adopted` journal must write `unadopting` (freeze) BEFORE
    // restoring cosmux hooks — otherwise, since store-write authority is a lock-free journal read,
    // there is a window where cosmux hooks are back while forge is still authorized (dual-writer).
    // Observed via a repair whose restore fails (another tmux than the adopted one): the journal must
    // already be `unadopting`, not still `adopted`.
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    let w = World::new("freeze");
    w.make_session_with_cosmux_hooks("node", false);
    assert_eq!(w.forge(&["adopt"]).0, 0);
    assert_eq!(w.journal_state().as_deref(), Some("adopted"));

    let other = [("FORGE_POD_TMUX_SOCKET", "forge-no-such-server")];
    let (code, _out, _err) = w.forge_env(&["adopt", "--repair"], &other);
    assert_ne!(code, 0, "repair with another tmux must fail");
    assert_eq!(
        w.journal_state().as_deref(),
        Some("unadopting"),
        "the journal must be frozen BEFORE the restore is attempted, never left `adopted`"
    );
}

#[test]
fn the_standalone_script_blocks_until_a_held_lock_is_released() {
    // Closes the acceptance leg checkpoint 4 deliberately refused to claim: the rollback script must
    // BLOCK on a lock the binary (here, a stand-in flock holder) is holding, not race it.
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    let has_flock = Command::new("flock")
        .arg("--help")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !has_flock {
        eprintln!("SKIP: flock(1) unavailable");
        return;
    }

    let w = World::new("block");
    w.make_session_with_cosmux_hooks("node", false);
    assert_eq!(w.forge(&["adopt"]).0, 0);
    assert!(w.journal_exists());

    let lock = w.journal_dir.join("pod-adoption.lock");
    // A stand-in holder keeps the lock for ~2s, exactly as an in-flight binary operation would.
    let mut holder = Command::new("flock")
        .arg("-x")
        .arg(&lock)
        .args(["-c", "sleep 2"])
        .spawn()
        .expect("spawn flock holder");
    std::thread::sleep(std::time::Duration::from_millis(300));

    // Launch the rollback script while the lock is held; it must not finish yet.
    let mut script = Command::new("bash")
        .arg(w.unadopt_script())
        .env("FORGE_POD_TMUX_SOCKET", &w.socket)
        .env("FORGE_POD_JOURNAL_DIR", &w.journal_dir)
        .env("FORGE_POD_SHIM_PATH", &w.shim)
        .spawn()
        .expect("spawn unadopt script");

    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(
        script.try_wait().unwrap().is_none(),
        "the script must still be BLOCKED on the held lock"
    );
    assert!(
        w.journal_exists(),
        "blocked script must not have removed the journal yet"
    );

    // Once the holder releases, the script proceeds and completes the rollback.
    holder.wait().unwrap();
    let status = script.wait().unwrap();
    assert!(status.success(), "script must succeed after the lock frees");
    assert!(!w.journal_exists(), "journal cleared once the script ran");
}

/// tmux reads `$x` and `%w` as ids, a `;` at the end as the end of the command, and `pl` as `plain`.
/// Adopt finds each of these sessions by its exact name, and both ways back find it again.
#[test]
fn sessions_that_tmux_cannot_look_up_by_name_are_adopted_and_rolled_back() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    for by_script in [true, false] {
        let w = World::new(if by_script { "odd-script" } else { "odd-forge" });
        let names = ["$x", "%w", "a;", "two words", " padded ", "plain", "pl"];
        let mut ids = Vec::new();
        for name in names {
            let escaped = name.replace(';', "\\;");
            let out = w.tmux(&[
                "new-session",
                "-d",
                "-P",
                "-F",
                "#{session_id}",
                "-s",
                &escaped,
            ]);
            assert!(out.status.success(), "{name}: {out:?}");
            let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
            // `pl` has no hook of its own: nothing may be reported or done for it via `plain`.
            if name != "pl" {
                let hook = "run-shell '/usr/bin/cosmux _pane-recover s >> /tmp/c.log 2>&1'";
                w.tmux(&["set-hook", "-t", &id, "pane-died", hook]);
            }
            ids.push((name, id));
        }
        let owner = |id: &str| w.hook(id, "pane-died");
        // A window name that reads like the fields of a dead pane holds nothing up.
        w.tmux(&["rename-window", "-t", &ids[0].1, "x|0|1|1|"]);

        let (code, out, err) = w.forge(&["adopt"]);
        assert_eq!(code, 0, "{out}{err}");
        for (name, id) in &ids {
            let forges = owner(id).contains(" pod _pane-recover");
            assert_eq!(forges, *name != "pl", "{name}: {}", owner(id));
        }

        if by_script {
            assert!(w.run_script(&w.socket).success());
        } else {
            let (code, out, err) = w.forge(&["unadopt"]);
            assert_eq!(code, 0, "{out}{err}");
        }
        for (name, id) in &ids {
            let cosmux = owner(id).contains("/usr/bin/cosmux _pane-recover");
            assert_eq!(cosmux, *name != "pl", "{name}: {}", owner(id));
        }
        assert!(!w.journal_exists());
    }
}

/// Sessions end every day, and a restart of the computer ends them all. Their hooks went with them, so the
/// adoption can be undone. It was impossible up to v1.10.0.
#[test]
fn an_adoption_can_be_undone_after_sessions_have_ended() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    // Which sessions end, and whether an older forge adopted: it did not write down which tmux it was.
    for (tag, all, old) in [
        ("one", false, false),
        ("all", true, false),
        ("old", true, true),
    ] {
        for by_script in [false, true] {
            let w = World::new(&format!("ended-{tag}-{by_script}"));
            w.make_session_with_cosmux_hooks("my solo", true);
            w.make_session_with_cosmux_hooks("stays", false);
            w.put_own(OWN, 0o755);
            let (code, out, err) = w.forge(&["adopt"]);
            assert_eq!(code, 0, "{out}{err}");
            if old {
                std::fs::remove_file(w.journal_dir.join("pod-adoption.tmux")).unwrap();
            }
            if all {
                w.kill_server();
            } else {
                w.tmux(&["kill-session", "-t", "=my solo"]);
            }

            let (works, said) = w.roll_back(by_script);
            assert!(works, "{tag}: {said}");
            assert!(said.contains("'my solo' has ended since"), "{tag}: {said}");
            assert_eq!(
                said.contains("'stays' has ended since"),
                all,
                "{tag}: {said}"
            );
            assert_eq!(
                said.contains("has no session any more"),
                all,
                "{tag}: {said}"
            );
            assert_eq!(text_of(&w.shim), OWN, "{tag}: {said}");
            assert!(!w.journal_exists() && !w.backup_exists(), "{tag}");
            assert!(!w.journal_dir.join("pod-adoption.tmux").exists(), "{tag}");
            if !all {
                assert!(w.hook("stays", "pane-died").contains("/usr/bin/cosmux"));
            }
        }
    }
}

/// Gone is only what the adopted tmux does not have any more. In any other case the hooks can be alive and
/// call forge, so nothing is cleared.
#[test]
fn a_session_with_another_name_and_another_tmux_stop_the_rollback() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    for by_script in [false, true] {
        let w = World::new(&format!("renamed-{by_script}"));
        w.make_session_with_cosmux_hooks("solo", false);
        assert_eq!(w.forge(&["adopt"]).0, 0);
        w.tmux(&["rename-session", "-t", "=solo", "duo"]);
        let (works, said) = w.roll_back(by_script);
        assert!(!works && said.contains("'duo' was called 'solo'"), "{said}");
        assert!(w.journal_exists() && w.backup_exists() && w.shim.exists());

        // Another tmux that runs, and has no session of that name.
        let real = w.socket.clone();
        let mut w = w;
        w.socket = format!("{real}-other");
        w.tmux(&["new-session", "-d", "-s", "other"]);
        let (works, said) = w.roll_back(by_script);
        assert!(
            !works && said.contains("were adopted in the tmux on"),
            "{said}"
        );
        assert!(w.journal_exists() && w.backup_exists() && w.shim.exists());
        w.kill_server();
        w.socket = real;

        w.tmux(&["rename-session", "-t", "=duo", "solo"]);
        let (works, said) = w.roll_back(by_script);
        assert!(works && !said.contains("has ended"), "{said}");
        assert!(w.hook("solo", "pane-died").contains("/usr/bin/cosmux"));
    }
}

/// cosmux is installed anew over the script of forge. Both could write the list of pods now, and cosmux
/// asks nobody. So forge changes nothing, says how to go on with either, and both files stay.
#[test]
fn two_programs_never_write_the_store() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    // One that writes the store as cosmux does, and one that can be started and not read.
    for (tag, mode, had_own) in [("run", 0o755, true), ("unread", 0o111, false)] {
        let w = World::new(&format!("two-{tag}"));
        w.make_session_with_cosmux_hooks("solo", false);
        if had_own {
            w.put_own(OWN, 0o755);
        }
        assert_eq!(w.forge(&["adopt"]).0, 0);
        let yaml = w.root.join("mypod.yaml");
        std::fs::write(
            &yaml,
            "name: mypod\nroot: /tmp\nwindows:\n  - name: w\n    panes:\n      - command: cat\n",
        )
        .unwrap();
        let pod = yaml.to_str().unwrap();
        let (code, out, err) = w.forge(&["start", pod]);
        assert_eq!(code, 0, "forge is the only one: {out}{err}");
        let store = w.store_dir.join("state.json");
        assert!(text_of(&store).contains("mypod"));

        let cosmux = format!("#!/bin/sh\necho cosmux > '{}'\n", store.display());
        w.put_own(&cosmux, mode);
        let before = text_of(&store);
        for args in [
            &["start", pod, "--force"][..],
            &["stop", "mypod"],
            &["reload", pod],
            &["adopt"],
        ] {
            let (code, out, err) = w.forge(args);
            assert_ne!(code, 0, "{args:?}: {out}");
            let ways = [
                "nothing was changed",
                "forge pod unadopt",
                "forge pod adopt",
            ];
            assert!(ways.iter().all(|way| err.contains(way)), "{args:?}: {err}");
            assert_eq!(err.contains("before-forge"), had_own, "{args:?}: {err}");
            assert_eq!(err.contains("readable"), mode == 0o111, "{args:?}: {err}");
        }
        assert_eq!(text_of(&store), before);
        let there = w.tmux(&["has-session", "-t", "=mypod"]);
        assert!(there.status.success(), "a refused command ends nothing");
        // `gc` writes only when it has something to drop.
        w.tmux(&["new-session", "-d", "-s", "other"]);
        w.tmux(&["kill-session", "-t", "=mypod"]);
        let (code, out, _) = w.forge(&["gc"]);
        assert_ne!(code, 0, "{out}");
        assert!(!out.contains("dropped"), "{out}");
        assert_eq!(text_of(&store), before);
        if mode == 0o755 {
            assert!(Command::new(&w.shim).status().unwrap().success());
            assert_eq!(text_of(&store), "cosmux\n", "the other one writes");
        }
        assert_eq!(text_of(&w.shim), cosmux);
        assert_eq!(had_own, w.kept().exists());

        // On with forge, in the way it says.
        std::fs::write(&store, before).unwrap();
        w.put_own(&cosmux, 0o755);
        let (code, out, err) = w.forge(&["unadopt"]);
        assert_eq!(code, 0, "{out}{err}");
        assert_eq!(text_of(&w.shim), cosmux);
        if had_own {
            std::fs::rename(w.kept(), w.root.join("old-cosmux")).unwrap();
        }
        assert_eq!(w.forge(&["adopt"]).0, 0);
        assert_eq!(text_of(&w.kept()), cosmux);
        let (code, out, err) = w.forge(&["gc"]);
        assert!(code == 0 && out.contains("dropped 'mypod'"), "{out}{err}");
        assert!(!text_of(&store).contains("mypod"));
    }
}

impl World {
    /// A pod of one window with two panes. When a pane ends it comes back, and says so in a file.
    fn pod_file(&self) -> PathBuf {
        let file = self.root.join("mypod.yaml");
        let text = format!(
            "name: mypod\nroot: {root}\nbefore_start:\n  - echo before >> {root}/ran\nwindows:\n  - name: w\n    \
             panes:\n      - command: cat\n      - command: cat\non_pane_dead:\n  - echo back >> {root}/ran\n",
            root = self.root.display()
        );
        std::fs::write(&file, text).unwrap();
        file
    }

    fn ran(&self) -> String {
        std::fs::read_to_string(self.root.join("ran")).unwrap_or_default()
    }

    fn list(&self) -> String {
        std::fs::read_to_string(self.store_dir.join("state.json")).unwrap_or_default()
    }

    fn runs(&self) -> bool {
        self.tmux(&["has-session", "-t", "=mypod"]).status.success()
    }
}

/// No cosmux on this computer, and no adoption: forge is the only one that writes the list, so every
/// command works. Up to v1.10.0 the first `start` ended with an error.
#[test]
fn without_cosmux_no_adoption_is_needed() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    let w = World::new("alone");
    let pod = w.pod_file();
    let pod = pod.to_str().unwrap();
    let works = |args: &[&str]| {
        let (code, out, err) = w.forge(args);
        assert_eq!(code, 0, "{args:?}: {out}{err}");
        out
    };
    works(&["start", pod]);
    assert!(w.runs() && w.list().contains("mypod"));
    assert!(works(&["ps"]).contains("mypod"));
    let (code, _, err) = w.forge(&["start", pod]);
    assert!(
        code != 0 && err.contains("--force"),
        "it runs already: {err}"
    );

    // A pane dies: it comes back, and the list is as it was.
    let list = w.list();
    let panes = || {
        let out = w.tmux(&[
            "list-panes",
            "-t",
            "=mypod:",
            "-F",
            "#{pane_dead} #{pane_pid}",
        ]);
        String::from_utf8(out.stdout).unwrap()
    };
    let before = panes();
    let pid = before.lines().nth(1).unwrap().split_once(' ').unwrap().1;
    Command::new("kill").args(["-9", pid]).status().unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !w.ran().contains("back") && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if !w.ran().contains("back") && panes().contains("1 ") {
        // tmux 3.2a does not run the hook each time, with or without forge.
        works(&["_pane-recover", "mypod"]);
    }
    let after = panes();
    assert!(w.ran().contains("back"), "{after}");
    assert!(after.lines().all(|pane| pane.starts_with("0 ")), "{after}");
    assert!(
        !after.contains(pid) && after.lines().count() == 2,
        "{after}"
    );
    assert_eq!(w.list(), list);

    works(&["reload", pod]);
    assert!(w.runs() && w.list().contains("mypod"));
    w.tmux(&["kill-session", "-t", "=mypod"]);
    assert!(works(&["gc"]).contains("dropped 'mypod'"));
    works(&["start", pod]);
    works(&["stop", "mypod"]);
    assert!(!w.runs() && !w.list().contains("mypod"));
    assert!(!w.journal_exists(), "no adoption came about");

    // An adoption and its way back leave it as it was: the list is still forge's own.
    works(&["adopt"]);
    works(&["start", pod]);
    // A copy of forge's script is no cosmux: it calls forge.
    let copy = w.root.join("home/bin/cosmux");
    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
    std::fs::copy(&w.shim, copy).unwrap();
    works(&["unadopt"]);
    works(&["stop", "mypod"]);

    // Begun during an adoption.
    let w = World::new("alone-adopted");
    let pod = w.pod_file();
    let pod = pod.to_str().unwrap();
    for args in [
        &["adopt"][..],
        &["start", pod],
        &["unadopt"],
        &["reload", pod],
    ] {
        let (code, out, err) = w.forge(args);
        assert_eq!(code, 0, "{args:?}: {out}{err}");
    }
}

/// Whatever speaks for a cosmux stops forge before it touches anything, and the message says what it is.
#[test]
fn beside_a_cosmux_forge_does_nothing_without_an_adoption() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let program = |path: PathBuf, text: &str, mode: u32| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path.display().to_string()
    };
    for tag in ["path", "home", "unread", "hook", "list", "later"] {
        let w = World::new(&format!("beside-{tag}"));
        let pod = w.pod_file();
        let pod = pod.to_str().unwrap();
        let mut path = path_without_cosmux();
        if tag == "later" {
            assert_eq!(w.forge(&["start", pod]).0, 0);
        } else {
            // One that a forge up to v1.10.0 started: it runs, and no list has it.
            w.tmux(&["new-session", "-d", "-s", "mypod"]);
        }
        let why = match tag {
            "path" => {
                let dir = w.root.join("opt");
                path = std::env::join_paths(std::env::split_paths(&path).chain([dir.clone()]))
                    .unwrap();
                program(dir.join("cosmux"), OWN, 0o755)
            }
            "unread" => program(w.root.join("home/.cargo/bin/cosmux"), OWN, 0o111),
            "hook" => {
                w.make_session_with_cosmux_hooks("other", false);
                "'other' calls cosmux".into()
            }
            "list" => {
                std::fs::write(w.store_dir.join("state.json"), "{\"pods\": {}}").unwrap();
                "did not begin the list".into()
            }
            _ => program(w.root.join("home/bin/cosmux"), OWN, 0o755),
        };
        let path = path.to_str().unwrap();
        let (list, ran) = (w.list(), w.ran());
        for args in [
            &["start", pod, "--force"][..],
            &["stop", "mypod"],
            &["reload", pod],
        ] {
            let (code, out, err) = w.forge_env(args, &[("PATH", path)]);
            assert_ne!(code, 0, "{tag} {args:?}: {out}");
            assert!(err.contains(&why), "{tag} {args:?}: {err}");
            assert!(err.contains("forge pod adopt"), "{tag} {args:?}: {err}");
        }
        assert!(w.runs(), "{tag}: a refused command ends nothing");
        assert_eq!((w.list(), w.ran()), (list, ran), "{tag}");
        assert_eq!(w.forge_env(&["ps"], &[("PATH", path)]).0, 0);

        // The way it says.
        let (code, out, err) = w.forge_env(&["adopt"], &[("PATH", path)]);
        assert_eq!(code, 0, "{tag}: {out}{err}");
        let (code, out, err) = w.forge_env(&["stop", "mypod"], &[("PATH", path)]);
        assert_eq!(code, 0, "{tag}: {out}{err}");
    }

    // A tmux that does not answer can have such a session.
    let w = World::new("beside-silent");
    let bin = w.root.join("opt");
    let silent = "#!/bin/sh\ncase \"$*\" in *-V*) exit 0 ;; esac\necho 'server exited unexpectedly' >&2\nexit 1\n";
    program(bin.join("tmux"), silent, 0o755);
    let path = std::env::join_paths([bin, "/usr/bin".into(), "/bin".into()]).unwrap();
    let (code, _, err) = w.forge_env(&["stop", "mypod"], &[("PATH", path.to_str().unwrap())]);
    assert!(code != 0 && err.contains("tmux does not say"), "{err}");
}

/// v1.10.0 started a pod, could not write it down, and ended with an error. The pod runs on.
#[test]
fn a_pod_that_runs_and_is_on_no_list_is_taken_up() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    let w = World::new("unlisted");
    let pod = w.pod_file();
    let pod = pod.to_str().unwrap();
    let forget = || std::fs::remove_file(w.store_dir.join("state.json")).unwrap();
    let pids = || {
        w.tmux(&["list-panes", "-t", "=mypod:", "-F", "#{pane_pid}"])
            .stdout
    };
    assert_eq!(w.forge(&["start", pod]).0, 0);
    forget();
    let (before, ran) = (pids(), w.ran());
    let (code, out, err) = w.forge(&["start", pod]);
    assert!(code == 0 && out.contains("runs already"), "{out}{err}");
    assert!(w.list().contains("mypod"));
    assert_eq!(
        (pids(), w.ran()),
        (before.clone(), ran),
        "nothing was started again"
    );

    forget();
    assert_eq!(w.forge(&["reload", pod]).0, 0);
    assert!(w.list().contains("mypod") && pids() != before);
    forget();
    assert_eq!(w.forge(&["stop", "mypod"]).0, 0);
    assert!(!w.runs());

    // A session of another kind has the name.
    w.tmux(&["new-session", "-d", "-s", "mypod", "-n", "mine"]);
    let (code, _, err) = w.forge(&["start", pod]);
    assert!(code != 0 && err.contains("--force"), "{err}");
    assert!(!w.list().contains("mypod"));
}

/// `stop pl` must not end a session called `plain`.
#[test]
fn a_name_that_starts_another_ones_name_is_not_that_one() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    let w = World::new("prefix");
    w.tmux(&["new-session", "-d", "-s", "plain"]);
    w.forge(&["stop", "pl"]);
    let left = w.tmux(&["list-sessions", "-F", "#{session_name}"]);
    assert_eq!(String::from_utf8_lossy(&left.stdout).trim(), "plain");
    w.forge(&["stop", "plain"]);
    assert!(!w.tmux(&["has-session", "-t", "=plain"]).status.success());
}

/// An older version stored `.` as the folder. Recovery runs in a tmux hook, somewhere else.
#[test]
fn a_pane_with_a_relative_folder_restarts_where_it_started() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    let w = World::new("relative");
    // The line break: tmux prints one line per pane, and a folder may hold any character.
    let project = w.root.join("p\n1|0|%0|main");
    std::fs::create_dir_all(project.join(".forge")).unwrap();
    let folder = project.to_str().unwrap();
    w.tmux(&["new-session", "-d", "-s", "old", "-n", "main", "-c", folder]);
    let started_in = w.tmux(&["display-message", "-p", "-t", "old", "#{pane_start_path}"]);
    if started_in.stdout.trim_ascii().is_empty() {
        eprintln!("SKIP: this tmux does not know where a pane started");
        return;
    }
    w.tmux(&["set-option", "-t", "old", "remain-on-exit", "on"]);
    // The pane leaves a file in its folder and ends. Restarted, it does the same again.
    let here = project.join("here");
    let appears = || {
        (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            here.exists()
        })
    };
    w.tmux(&["respawn-pane", "-k", "-t", "old", "touch here; exit 1"]);
    assert!(appears());
    let dead = || {
        w.tmux(&["list-panes", "-t", "old", "-F", "#{pane_dead}"])
            .stdout
    };
    for _ in 0..100 {
        if dead().starts_with(b"1") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    std::fs::remove_file(&here).unwrap();
    w.seed_pod_record("old", "main", Path::new("."), "", "T-1");
    let (code, out, err) = w.forge(&["_pane-recover", "old"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(appears(), "{out}{err}");
    let events = std::fs::read_to_string(project.join(".forge/events.jsonl")).unwrap();
    assert!(events.contains("T-1"), "{events}");
}

#[test]
fn a_reload_without_the_pod_file_leaves_the_pod_running() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    let world = World::new("reload");
    world.tmux(&["new-session", "-d", "-s", "mypod"]);
    let output = common::forge_std()
        .args(["pod", "reload", "mypod"])
        .current_dir(&world.root)
        .env("HOME", world.root.join("home"))
        .env("FORGE_POD_FLEET_DIR", world.root.join("not-there"))
        .env("FORGE_POD_TMUX_SOCKET", &world.socket)
        .env("FORGE_POD_STATE_DIR", &world.store_dir)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains("no pod config found"), "{said}");
    let there = world.tmux(&["has-session", "-t", "mypod"]);
    assert!(there.status.success(), "the pod was stopped");
}

// With the quotation marks that tmux writes, as in the list of an adoption.
const COSMUX: &str = r#"run-shell "/opt/x/cosmux _pane-recover s""#;
const MINE: &str = r#"run-shell "true my-own""#;

impl World {
    fn text(&self, args: &[&str]) -> String {
        let out = self.tmux(args);
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    /// Who owns the `pane-died` hooks of a window: `cosmux`, `forge`, `mine`, in order.
    fn owners(&self, window: &str) -> Vec<&'static str> {
        let shown = self.text(&["show-options", "-w", "-t", window, "pane-died"]);
        let owner = |line: &str| match line {
            l if l.contains(" pod _pane-recover s") => "forge",
            l if l.contains("/opt/x/cosmux _pane-recover s") => "cosmux",
            l if l.contains("my-own") => "mine",
            other => panic!("{other}"),
        };
        let hooks = shown.lines().filter(|line| line.contains("] "));
        hooks.map(owner).collect()
    }

    /// A session with the windows A, B and C. A and C have the hook of cosmux, A one of the user's too.
    fn three_windows(&self) -> [String; 3] {
        self.tmux(&["new-session", "-d", "-s", "s", "-n", "A"]);
        for name in ["B", "C"] {
            self.tmux(&["new-window", "-d", "-t", "=s:", "-n", name]);
        }
        let ids = self.text(&["list-windows", "-t", "=s:", "-F", "#{window_id}"]);
        let ids: Vec<String> = ids.lines().map(String::from).collect();
        self.tmux(&["set-hook", "-t", &ids[0], "pane-died", COSMUX]);
        self.tmux(&["set-hook", "-a", "-t", &ids[0], "pane-died", MINE]);
        self.tmux(&["set-hook", "-t", &ids[2], "pane-died", COSMUX]);
        ids.try_into().unwrap()
    }

    fn all_owners(&self, windows: &[String; 3]) -> [Vec<&'static str>; 3] {
        windows.each_ref().map(|window| self.owners(window))
    }
}

/// `pane-died` belongs to a window of tmux. With the session as the target, forge saw only the window in
/// front, up to v1.10.0: `adopt` and `unadopt` missed the others and said that all was done.
#[test]
fn hooks_are_taken_and_put_back_in_every_window_whichever_is_in_front() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    let before = [vec!["cosmux", "mine"], vec![], vec!["cosmux"]];
    let adopted = [vec!["forge", "mine"], vec![], vec!["forge"]];
    for by_script in [false, true] {
        for (front, later) in [(0, 1), (1, 0), (1, 1), (2, 1)] {
            let w = World::new(&format!("windows-{by_script}-{front}{later}"));
            let ids = w.three_windows();
            w.tmux(&["select-window", "-t", &ids[front]]);
            let (code, out, err) = w.forge(&["adopt"]);
            assert_eq!(code, 0, "{out}{err}");
            assert_eq!(w.all_owners(&ids), adopted, "in front: {front}");

            w.tmux(&["select-window", "-t", &ids[later]]);
            let (works, said) = w.roll_back(by_script);
            assert!(works && !said.contains("goes nowhere"), "{said}");
            assert_eq!(w.all_owners(&ids), before, "in front: {front}, {later}");
            assert!(!w.journal_exists() && !w.backup_exists());
        }
    }
}

/// What is not where it was: a window that was closed or moved, a session that was started anew, and an
/// adoption by a forge that wrote down no window. A hook never goes into a window that never had one.
#[test]
fn a_hook_goes_back_to_its_window_or_nowhere() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    let forge = |w: &World| {
        let shown = w.text(&["list-windows", "-a", "-F", "#{window_id}"]);
        let forge = |id: &&str| w.owners(id).contains(&"forge");
        shown.lines().filter(forge).count()
    };
    for by_script in [false, true] {
        let start = |tag: &str| {
            let w = World::new(&format!("place-{tag}-{by_script}"));
            let ids = w.three_windows();
            w.tmux(&["select-window", "-t", &ids[1]]);
            assert_eq!(w.forge(&["adopt"]).0, 0);
            (w, ids)
        };

        let (w, ids) = start("closed");
        w.tmux(&["kill-window", "-t", &ids[2]]);
        let (works, said) = w.roll_back(by_script);
        assert!(works && said.contains("'s' goes nowhere"), "{said}");
        assert_eq!(w.owners(&ids[0]), ["cosmux", "mine"]);
        assert_eq!((w.owners(&ids[1]).len(), forge(&w)), (0, 0));

        let (w, ids) = start("moved");
        w.tmux(&["new-session", "-d", "-s", "other"]);
        w.tmux(&["move-window", "-s", &ids[2], "-t", "other:"]);
        let (works, said) = w.roll_back(by_script);
        assert!(works, "{said}");
        assert_eq!(w.owners(&ids[2]), ["cosmux"]);
        assert_eq!(forge(&w), 0);

        // The user took forge's hook out of one window meanwhile, and put one of their own there.
        let (w, ids) = start("changed");
        w.tmux(&["set-hook", "-t", &ids[2], "pane-died", MINE]);
        let (works, said) = w.roll_back(by_script);
        assert!(works, "{said}");
        assert_eq!(w.owners(&ids[2]), ["mine", "cosmux"]);

        // Another run of tmux: its windows have the same ids and never had a hook.
        let (w, ids) = start("anew");
        w.kill_server();
        w.tmux(&["new-session", "-d", "-s", "s", "-n", "A"]);
        for name in ["B", "C"] {
            w.tmux(&["new-window", "-d", "-t", "=s:", "-n", name]);
        }
        let again = w.text(&["list-windows", "-t", "=s:", "-F", "#{window_id}"]);
        assert_eq!(again.lines().collect::<Vec<_>>(), ids);
        let (works, said) = w.roll_back(by_script);
        assert!(works && said.contains("'s' goes nowhere"), "{said}");
        assert!(w.all_owners(&ids).iter().all(Vec::is_empty));

        // A forge up to v1.10.0 adopted: no window in its lines. It wrote a second hook on a line of its own
        // and took it out of the window.
        let old = |w: &World, front: &str| {
            let text = format!("s\tpane-died\t{COSMUX}\npane-died[1] {MINE}\n");
            std::fs::write(w.journal_dir.join("pod-adoption.hooks"), text).unwrap();
            w.tmux(&["select-window", "-t", front]);
        };
        let (w, ids) = start("old");
        old(&w, &ids[1]);
        w.tmux(&["set-hook", "-u", "-t", &ids[0], "pane-died[1]"]);
        let (works, said) = w.roll_back(by_script);
        assert!(works && said.contains("goes nowhere"), "{said}");
        assert!(
            said.contains("my-own") && !said.contains("cosmux _pane"),
            "{said}"
        );
        let back = [vec!["cosmux"], vec![], vec!["cosmux"]];
        assert_eq!(w.all_owners(&ids), back);

        let (w, ids) = start("old-none");
        for id in [&ids[0], &ids[2]] {
            w.tmux(&["set-hook", "-u", "-t", id, "pane-died"]);
        }
        old(&w, &ids[1]);
        let (works, said) = w.roll_back(by_script);
        assert!(works && said.contains("/opt/x/cosmux"), "{said}");
        assert!(said.contains("goes nowhere"), "{said}");
        assert!(w.all_owners(&ids).iter().all(Vec::is_empty));
    }
}

/// A forge up to v1.10.0 adopted the window in front and called that all. `adopt` once more takes the rest.
#[test]
fn an_adoption_that_missed_a_window_is_completed() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    for by_script in [false, true] {
        let w = World::new(&format!("missed-{by_script}"));
        let ids = w.three_windows();
        w.tmux(&["set-hook", "-u", "-t", &ids[2], "pane-died"]);
        assert_eq!(w.forge(&["adopt"]).0, 0);
        let text = format!("s\tpane-died\t{COSMUX}\n");
        std::fs::write(w.journal_dir.join("pod-adoption.hooks"), text).unwrap();
        w.tmux(&["set-hook", "-t", &ids[2], "pane-died", COSMUX]);
        w.tmux(&["select-window", "-t", &ids[1]]);

        // It breaks off in the middle: no writes until it is whole.
        let halted = [("FORGE_POD_ADOPT_FAIL_AT", "hooks:s/after-pending")];
        assert_ne!(w.forge_env(&["adopt"], &halted).0, 0);
        assert_eq!(w.journal_state().as_deref(), Some("adopting"));
        let (code, out, err) = w.forge(&["adopt"]);
        assert_eq!(code, 0, "{out}{err}");
        assert_eq!(
            w.all_owners(&ids),
            [vec!["forge", "mine"], vec![], vec!["forge"]]
        );
        assert_eq!(w.journal_state().as_deref(), Some("adopted"));
        assert!(w.forge(&["adopt"]).1.contains("already adopted"));

        let (works, said) = w.roll_back(by_script);
        assert!(works && !said.contains("goes nowhere"), "{said}");
        let before = [vec!["cosmux", "mine"], vec![], vec!["cosmux"]];
        assert_eq!(w.all_owners(&ids), before);
    }
}

/// The look for a cosmux, without an adoption, and that for a session with another name.
#[test]
fn a_hook_in_a_window_that_is_not_in_front_is_seen() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    let w = World::new("seen");
    let pod = w.pod_file();
    let ids = w.three_windows();
    w.tmux(&["select-window", "-t", &ids[1]]);
    let (code, _, err) = w.forge(&["start", pod.to_str().unwrap()]);
    assert!(code != 0 && err.contains("'s' calls cosmux"), "{err}");
    assert!(!w.runs());

    for by_script in [false, true] {
        let w = World::new(&format!("seen-renamed-{by_script}"));
        let ids = w.three_windows();
        assert_eq!(w.forge(&["adopt"]).0, 0);
        w.tmux(&["select-window", "-t", &ids[1]]);
        w.tmux(&["rename-session", "-t", "=s", "duo"]);
        let (works, said) = w.roll_back(by_script);
        assert!(!works && said.contains("'duo' was called 's'"), "{said}");
        assert_eq!(w.owners(&ids[0]), ["forge", "mine"]);
        assert!(w.journal_exists() && w.backup_exists());
    }
}

impl World {
    /// Start the pod `forge-test`: `windows` with a name and commands each. A command writes its name into `ran` when
    /// it starts, and ends when it is told so by Ctrl-D.
    fn start_pod(&self, base: &str, windows: &[(&str, &[&str])]) -> PathBuf {
        self.tmux(&["new-session", "-d", "-s", "keep"]);
        self.tmux(&["set-option", "-g", "pane-base-index", base]);
        // The hooks run with what tmux has, so it has to have this world.
        for (name, value) in [
            ("FORGE_POD_JOURNAL_DIR", self.journal_dir.to_str().unwrap()),
            ("FORGE_POD_STATE_DIR", self.store_dir.to_str().unwrap()),
            ("FORGE_POD_SHIM_PATH", self.shim.to_str().unwrap()),
            ("FORGE_POD_TMUX_SOCKET", &self.socket),
        ] {
            self.tmux(&["set-environment", "-g", name, value]);
        }
        self.tmux(&["set-option", "-g", "default-command", "/bin/sh"]);
        let mut text = format!(
            "name: forge-test\nroot: {}\nwindows:\n",
            self.root.display()
        );
        for (name, commands) in windows {
            text += &format!("  - name: {name}\n    panes:\n");
            for command in *commands {
                text += &format!("      - command: echo {command} >> ran; exec cat\n");
            }
        }
        text += "on_pane_dead:\n  - \"true\"\n";
        let file = self.root.join("p.yaml");
        std::fs::write(&file, text).unwrap();
        let (code, out, err) = self.forge(&["start", file.to_str().unwrap()]);
        assert_eq!(code, 0, "{out}{err}");
        assert!(err.is_empty(), "{err}");
        let wanted: usize = windows.iter().map(|(_, commands)| commands.len()).sum();
        assert!(
            within(|| self.ran().lines().count() == wanted),
            "{}",
            self.ran()
        );
        file
    }

    /// The panes of the pod, in order.
    fn panes(&self) -> Vec<String> {
        let ids = self.text(&["list-panes", "-s", "-t", "=forge-test", "-F", "#{pane_id}"]);
        ids.lines().map(String::from).collect()
    }

    fn dead(&self, pane: &str) -> bool {
        self.text(&["display-message", "-p", "-t", pane, "#{pane_dead}"]) == "1"
    }

    /// End the program of a pane, and say what was started after that.
    fn end(&self, pane: &str) -> String {
        std::fs::remove_file(self.root.join("ran")).ok();
        self.tmux(&["send-keys", "-t", pane, "C-d"]);
        if !within(|| !self.ran().is_empty()) && self.dead(pane) {
            // tmux 3.2a does not run the hook each time, with or without forge. `hooked` looks at the hook.
            self.forge(&["_pane-recover", "forge-test"]);
            within(|| !self.ran().is_empty());
        }
        self.ran().trim_end().to_string()
    }

    /// Every window of the pod has the hook once.
    fn hooked(&self) -> bool {
        let windows = self.text(&["list-windows", "-t", "=forge-test:", "-F", "#{window_id}"]);
        let once = |id: &str| {
            let shown = self.text(&["show-options", "-w", "-t", id, "pane-died"]);
            shown.matches(" pod _pane-recover forge-test ").count() == 1
        };
        !windows.is_empty() && windows.lines().all(once)
    }
}

fn within(done: impl Fn() -> bool) -> bool {
    (0..60).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(50));
        done()
    })
}

/// Up to v1.10.0 only the last window got its panes back, and with the `pane-base-index` 0 of tmux each pane
/// but the first got the command of the one before it.
#[test]
fn a_dead_pane_comes_back_in_every_window_with_its_own_command() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    for base in ["0", "1"] {
        let w = World::new(&format!("every-{base}"));
        w.start_pod(
            base,
            &[
                ("one", &["a", "b", "c"]),
                ("two", &["d", "e"]),
                ("three", &["f"]),
            ],
        );
        assert!(w.hooked());
        let panes = w.panes();
        for (pane, own) in panes.iter().zip(["a", "b", "c", "d", "e", "f"]) {
            assert_eq!(w.end(pane), own, "pane-base-index {base}");
            assert!(!w.dead(pane));
        }
        // Again, now that each was started a second time.
        assert_eq!(w.end(&panes[1]), "b");
        assert_eq!(w.panes(), panes);
    }
}

/// The user works in the pod too: closes, moves and adds panes, and gives windows other names.
#[test]
fn a_pane_gets_its_own_command_or_none() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    let w = World::new("own");
    let file = w.start_pod("0", &[("one", &["a", "b", "c"]), ("two", &["d", "e"])]);
    let [a, b, c, d, e] = w.panes().try_into().unwrap();
    w.tmux(&["kill-pane", "-t", &a]);
    assert_eq!(w.end(&b), "b");
    w.tmux(&["rename-window", "-t", "=forge-test:two", "one"]);
    assert_eq!(w.end(&d), "d");
    w.tmux(&["swap-pane", "-s", &c, "-t", &e]);
    assert_eq!((w.end(&c), w.end(&e)), ("c".into(), "e".into()));
    // A pane of the user's own closes as usual, and nothing is started for it.
    let own = w.text(&["split-window", "-P", "-F", "#{pane_id}", "-t", &b, "cat"]);
    assert_eq!(w.end(&own), "");
    assert!(!w.panes().contains(&own));

    // A pod of an older forge has no marks. Its panes are known by their place, while none was closed.
    let unmarked = || {
        assert_eq!(w.forge(&["reload", file.to_str().unwrap()]).0, 0);
        assert!(within(|| w.ran().lines().count() == 5), "{}", w.ran());
        for pane in w.panes() {
            w.tmux(&["set-option", "-p", "-u", "-t", &pane, "@forge_pane"]);
        }
        w.panes()
    };
    std::fs::remove_file(w.root.join("ran")).ok();
    let panes = unmarked();
    assert_eq!(
        (w.end(&panes[2]), w.end(&panes[4])),
        ("c".into(), "e".into())
    );
    w.tmux(&["kill-pane", "-t", &panes[0]]);
    assert_eq!(w.end(&panes[2]), "");
    assert!(w.dead(&panes[2]));
    let (code, _, err) = w.forge(&["_pane-recover", "forge-test"]);
    assert!(code == 0 && err.contains("2 pane(s) now and 3"), "{err}");
    assert!(err.contains("forge pod reload"), "{err}");
    assert_eq!(w.end(&panes[4]), "e", "the other window is still sure");
}

/// v1.10.0 started a pod, on a computer without cosmux, and gave only one window its hook.
#[test]
fn a_pod_that_is_taken_up_gets_its_hooks_in_every_window() {
    if !tmux_available() {
        eprintln!("SKIP: tmux unavailable");
        return;
    }
    let w = World::new("taken-up");
    let file = w.start_pod("0", &[("one", &["a", "b"]), ("two", &["c"])]);
    let panes = w.panes();
    for pane in &panes {
        w.tmux(&["set-option", "-p", "-u", "-t", pane, "@forge_pane"]);
        w.tmux(&["set-option", "-p", "-u", "-t", pane, "remain-on-exit"]);
    }
    w.tmux(&["set-hook", "-u", "-t", &panes[0], "pane-died"]);
    std::fs::remove_file(w.store_dir.join("state.json")).unwrap();
    let (code, out, err) = w.forge(&["start", file.to_str().unwrap()]);
    assert!(code == 0 && out.contains("runs already"), "{out}{err}");
    assert_eq!(w.panes(), panes);
    assert!(w.hooked());
    assert_eq!(
        (w.end(&panes[1]), w.end(&panes[2])),
        ("b".into(), "c".into())
    );
}
