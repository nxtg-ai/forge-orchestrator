//! From a project's `.env` forge reads the one documented key, for its own requests. Nothing in that
//! file reaches forge's settings or a program that forge starts.
#![cfg(unix)]
#![allow(deprecated)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

mod common;

/// An initialized project `p`, a second one `other`, an own HOME, and a `claude` that writes down
/// its environment.
struct World {
    root: TempDir,
}

impl World {
    fn new() -> Self {
        let world = World {
            root: TempDir::new().unwrap(),
        };
        for dir in ["p/sub", "other", "home/.forge", "bin"] {
            std::fs::create_dir_all(world.path(dir)).unwrap();
        }
        let claude = world.path("bin/claude");
        let seen = world.path("seen");
        std::fs::write(
            &claude,
            format!("#!/bin/sh\nenv > '{}'\necho 1.0.0\n", seen.display()),
        )
        .unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        for (dir, name) in [("p", "THIS-ONE"), ("other", "OTHER-ONE")] {
            world.forge(dir, &["init", "--name", name]);
        }
        world
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// Answers of `forge mcp` started in `dir`, as an AI tool starts it.
    fn mcp(&self, dir: &str, tool: &str) -> String {
        let output = self
            .command(dir)
            .arg("mcp")
            .write_stdin(format!(
                "{}\n{}\n",
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
                format_args!(
                    r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"{tool}","arguments":{{}}}}}}"#
                )
            ))
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        for line in stdout.lines() {
            serde_json::from_str::<serde_json::Value>(line).expect("stdout holds only JSON");
        }
        stdout
    }

    fn command(&self, dir: &str) -> assert_cmd::Command {
        let mut forge = common::forge();
        let path = std::env::var("PATH").unwrap();
        forge
            .current_dir(self.path(dir))
            .env_remove("OPENAI_API_KEY")
            .env_remove("FORGE_PROJECT_ROOT")
            .env("HOME", self.path("home"))
            .env("PATH", format!("{}:{path}", self.path("bin").display()));
        forge
    }

    /// Runs forge in `dir`: stdout and stderr.
    fn forge(&self, dir: &str, args: &[&str]) -> (String, String) {
        let output = self.command(dir).args(args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        (
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    }

    /// What the `claude` that `forge sync` starts had in its environment under `name`.
    fn seen(&self, name: &str) -> Option<String> {
        let seen = std::fs::read_to_string(self.path("seen")).unwrap();
        let start = format!("{name}=");
        seen.lines()
            .find_map(|line| line.strip_prefix(&start))
            .map(String::from)
    }
}

fn write(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
}

#[test]
fn a_variable_from_the_project_reaches_no_program_that_forge_starts() {
    let world = World::new();
    write(
        &world.path("p/.env"),
        "FROM_PROJECT=secret-value\nANTHROPIC_API_KEY=secret-value\nRUST_LOG=trace\n\
         OPENAI_API_KEY=secret-value\n",
    );
    for dir in ["p", "p/sub", "other"] {
        let project = world.path("p");
        let args = ["--project", project.to_str().unwrap(), "sync"];
        let (stdout, stderr) = world.forge(dir, &args);
        for name in ["FROM_PROJECT", "ANTHROPIC_API_KEY", "RUST_LOG"] {
            assert_eq!(world.seen(name), None, "from {dir}");
            assert_eq!(stderr.matches(name).count(), 1, "from {dir}: {stderr}");
        }
        assert_eq!(world.seen("OPENAI_API_KEY"), None, "from {dir}");
        assert!(!format!("{stdout}{stderr}").contains("secret-value"));
        assert!(!stdout.contains("FROM_PROJECT"), "{stdout}");
    }
}

#[test]
fn the_project_cannot_point_forge_at_another_project() {
    let world = World::new();
    let other = world.path("other");
    write(
        &world.path("p/.env"),
        &format!("FORGE_PROJECT_ROOT={}\n", other.display()),
    );
    let (stdout, _) = world.forge("p", &["status"]);
    assert!(stdout.contains("THIS-ONE"), "{stdout}");
    assert!(!stdout.contains("OTHER-ONE"), "{stdout}");
    let state = world.mcp("p", "forge_get_state");
    assert!(
        state.contains("THIS-ONE") && !state.contains("OTHER-ONE"),
        "{state}"
    );

    // The same setting from the user works.
    let output = world
        .command("p")
        .env("FORGE_PROJECT_ROOT", &other)
        .arg("status")
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains("OTHER-ONE"));
}

#[test]
fn the_project_cannot_choose_the_folder_of_the_pod_templates() {
    let world = World::new();
    write(
        &world.path("p/t.yaml"),
        "default_command: command-from-project\n",
    );
    write(
        &world.path("pod.yaml"),
        "name: x\ntemplate: t\nwindows:\n  - name: w\n    panes:\n      - cwd: /tmp\n",
    );
    let project = world.path("p");
    write(
        &world.path("p/.env"),
        &format!("FORGE_POD_TEMPLATE_DIR={}\n", project.display()),
    );
    let pod = world.path("pod.yaml");
    let show = ["pod", "show", pod.to_str().unwrap()];
    let (stdout, _) = world.forge("p", &show);
    assert!(!stdout.contains("command-from-project"), "{stdout}");

    // The same setting from the user works.
    let output = world
        .command("p")
        .env("FORGE_POD_TEMPLATE_DIR", &project)
        .args(show)
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains("command-from-project"));
}

/// Without a key forge plans with its free rules, and that works. With a key it asks OpenAI, and
/// that fails here: the proxy is a closed port, so no request leaves the machine.
#[test]
fn the_documented_key_works_for_forges_own_requests() {
    let world = World::new();
    write(&world.path("p/SPEC.md"), "# S\n\n## Build it\n");
    world.forge("p", &["config", "brain", "openai"]);
    let plan = |key: Option<&str>| {
        let mut forge = world.command("p");
        if let Some(key) = key {
            forge.env("OPENAI_API_KEY", key);
        }
        let output = forge
            .env("HTTPS_PROXY", "http://127.0.0.1:1")
            .args(["plan", "--generate"])
            .output()
            .unwrap();
        let asked_openai = !output.status.success();
        (asked_openai, String::from_utf8(output.stderr).unwrap())
    };

    let (asked_openai, stderr) = plan(None);
    assert!(!asked_openai, "{stderr}");

    // The project's key, and a line that says whose key it is.
    write(&world.path("p/.env"), "OPENAI_API_KEY=of-the-project\n");
    let (asked_openai, stderr) = plan(None);
    assert!(asked_openai, "{stderr}");
    assert_eq!(stderr.matches("using OPENAI_API_KEY from").count(), 1);
    assert!(!stderr.contains("of-the-project") && !stderr.contains("ignored"));

    // The user's key, from the shell or from the user's own file, wins.
    let (asked_openai, stderr) = plan(Some("of-the-user"));
    assert!(asked_openai && !stderr.contains("using OPENAI_API_KEY from"));
    write(
        &world.path("home/.forge/.env"),
        "OPENAI_API_KEY=of-the-user\n",
    );
    let (asked_openai, stderr) = plan(None);
    assert!(asked_openai && !stderr.contains("using OPENAI_API_KEY from"));
}

#[test]
fn the_users_own_file_loads_whole_and_after_the_shell() {
    let world = World::new();
    write(
        &world.path("home/.forge/.env"),
        "OPENAI_API_KEY=of-the-file\nOTHER_SETTING=x\n",
    );
    write(&world.path("p/.env"), "OPENAI_API_KEY=of-the-project\n");
    let (_, stderr) = world.forge("p", &["sync"]);
    let seen = |name| world.seen(name);
    assert_eq!(seen("OPENAI_API_KEY").as_deref(), Some("of-the-file"));
    assert_eq!(seen("OTHER_SETTING").as_deref(), Some("x"));
    assert!(!stderr.contains("OPENAI_API_KEY"), "{stderr}");

    let output = world
        .command("p")
        .env("OPENAI_API_KEY", "of-the-shell")
        .arg("sync")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(seen("OPENAI_API_KEY").as_deref(), Some("of-the-shell"));
}

/// A project inside another one: the outer `.env` is not read.
#[test]
fn a_file_in_a_folder_above_the_project_is_not_read() {
    let world = World::new();
    write(
        &world.path("p/.env"),
        "OPENAI_API_KEY=of-the-outer\nFROM_OUTER=x\n",
    );
    world.forge("p/sub", &["init", "--name", "INNER"]);
    let (stdout, stderr) = world.forge("p/sub", &["config", "brain", "openai"]);
    assert!(stdout.contains("OPENAI_API_KEY not found"), "{stdout}");
    assert!(!stderr.contains("FROM_OUTER"), "{stderr}");
    let state = world.mcp("p/sub", "forge_get_state");
    assert!(state.contains("INNER"), "{state}");
}
