//! An id or a category stays inside its own folder. One that could lead out is refused, and what
//! existing projects use keeps working.
#![allow(deprecated)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tempfile::TempDir;

mod common;

/// Two initialized projects next to each other: `a`, which the tests talk to, and `b`.
fn projects() -> TempDir {
    let root = TempDir::new().unwrap();
    for name in ["a", "b"] {
        let dir = root.path().join(name);
        std::fs::create_dir(&dir).unwrap();
        common::git()
            .arg("init")
            .current_dir(&dir)
            .output()
            .unwrap();
        common::forge()
            .args(["--project", dir.to_str().unwrap(), "init", "--name", name])
            .assert()
            .success();
    }
    call(
        &root.path().join("b"),
        "forge_capture_knowledge",
        json!({"title": "note", "content": "ONLY-IN-B", "category": "research"}),
    )
    .unwrap();
    call(
        &root.path().join("b"),
        "forge_create_task",
        json!({"title": "task", "description": "ONLY-IN-B"}),
    )
    .unwrap();
    root
}

/// One tool call to a server bound to `project`: the text, as `Err` when the tool refused.
fn call(project: &Path, tool: &str, arguments: Value) -> Result<String, String> {
    let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}});
    let request = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": tool, "arguments": arguments}});
    let output = common::forge()
        .args(["--project", project.to_str().unwrap(), "mcp"])
        .write_stdin(format!("{init}\n{request}\n"))
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let reply: Value = serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
    let result = &reply["result"];
    let text = result["content"][0]["text"].as_str().unwrap().to_string();
    if result["isError"] == true {
        Err(text)
    } else {
        Ok(text)
    }
}

/// Every file under `dir` with its content.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files(&path));
        } else {
            found.insert(path.clone(), std::fs::read(&path).unwrap());
        }
    }
    found
}

#[test]
fn knowledge_category_must_stay_in_its_folder() {
    let root = projects();
    let a = root.path().join("a");
    let other = root.path().join("b/.forge/knowledge/research");
    for category in [
        "../../../b/.forge/knowledge/research",
        other.to_str().unwrap(),
        "..",
        ".",
        "",
    ] {
        let reply = call(&a, "forge_get_knowledge", json!({"category": category}));
        assert!(reply.is_err(), "{category:?} was accepted: {reply:?}");
    }
}

#[test]
fn task_id_must_stay_in_its_folder() {
    let root = projects();
    let a = root.path().join("a");
    let before = files(root.path());
    let other = root.path().join("b/.forge/tasks/T-001");
    for id in ["../../../b/.forge/tasks/T-001", other.to_str().unwrap()] {
        for (tool, arguments) in [
            (
                "forge_claim_task",
                json!({"task_id": id, "agent": "claude"}),
            ),
            (
                "forge_complete_task",
                json!({"task_id": id, "result_summary": "x"}),
            ),
        ] {
            let reply = call(&a, tool, arguments);
            assert!(reply.is_err(), "{tool} accepted {id:?}: {reply:?}");
        }
        // PATH holds no agent CLI, so nothing can start even if the id were accepted.
        let output = common::forge()
            .env("PATH", "/nonexistent")
            .args(["--project", a.to_str().unwrap(), "run", "--task", id])
            .args(["--agent", "claude"])
            .output()
            .unwrap();
        let said = String::from_utf8(output.stdout).unwrap();
        assert!(said.contains("not found"), "forge run {id:?}: {said}");
    }
    assert_eq!(files(root.path()), before, "a refused id changed a file");
}

#[test]
fn a_stored_task_whose_id_leads_out_is_left_alone() {
    let root = projects();
    let a = root.path().join("a");
    let stored = std::fs::read_to_string(root.path().join("b/.forge/tasks/T-001.json")).unwrap();
    let mut task: Value = serde_json::from_str(&stored).unwrap();
    task["id"] = json!("../../../outside");
    std::fs::write(a.join(".forge/tasks/T-900.json"), task.to_string()).unwrap();
    let before = files(root.path());

    for (tool, arguments) in [
        (
            "forge_claim_task",
            json!({"task_id": "T-900", "agent": "claude"}),
        ),
        ("forge_complete_task", json!({"task_id": "T-900"})),
    ] {
        let reply = call(&a, tool, arguments);
        assert!(reply.is_err(), "{tool} accepted the stored id: {reply:?}");
    }
    assert_eq!(files(root.path()), before);

    let listed = call(&a, "forge_get_tasks", json!({})).unwrap();
    assert!(!listed.contains("outside"), "{listed}");
}

#[test]
fn names_that_existing_projects_use_keep_working() {
    let root = projects();
    let b = root.path().join("b");
    call(
        &b,
        "forge_claim_task",
        json!({"task_id": "T-001", "agent": "claude"}),
    )
    .unwrap();
    call(
        &b,
        "forge_complete_task",
        json!({"task_id": "T-001", "result_summary": "ok"}),
    )
    .unwrap();

    // The four named categories, the one forge files unknown ones under, and a folder made by hand.
    let research = b.join(".forge/knowledge/research");
    for category in [
        "decisions",
        "learnings",
        "patterns",
        "uncategorized",
        "my_notes.v2",
        "release notes",
    ] {
        let dir = b.join(".forge/knowledge").join(category);
        std::fs::create_dir_all(&dir).unwrap();
        for file in std::fs::read_dir(&research).unwrap() {
            let file = file.unwrap();
            std::fs::copy(file.path(), dir.join(file.file_name())).unwrap();
        }
    }
    for category in [
        "research",
        "decisions",
        "learnings",
        "patterns",
        "uncategorized",
        "my_notes.v2",
        "release notes",
    ] {
        let reply = call(&b, "forge_get_knowledge", json!({"category": category})).unwrap();
        assert!(reply.contains("ONLY-IN-B"), "{category}: {reply}");
    }
}

#[cfg(unix)]
#[test]
fn a_link_out_of_the_project_is_refused() {
    let root = projects();
    let a = root.path().join("a");
    let research = a.join(".forge/knowledge/research");
    let _ = std::fs::remove_dir_all(&research);
    std::os::unix::fs::symlink(root.path().join("b/.forge/knowledge/research"), &research).unwrap();
    for arguments in [json!({"category": "research"}), json!({})] {
        let reply = call(&a, "forge_get_knowledge", arguments);
        assert!(reply.is_err(), "{reply:?}");
    }
    common::forge()
        .args(["--project", a.to_str().unwrap(), "status"])
        .assert()
        .failure();
}

/// As in v1.8.5: a task id with a space, and a pod whose name has one.
#[test]
fn names_with_a_space_keep_working() {
    let root = projects();
    let b = root.path().join("b");
    let stored = std::fs::read_to_string(b.join(".forge/tasks/T-001.json")).unwrap();
    std::fs::write(
        b.join(".forge/tasks/release candidate.json"),
        stored.replace("\"T-001\"", "\"release candidate\""),
    )
    .unwrap();
    assert!(
        call(&b, "forge_get_tasks", json!({}))
            .unwrap()
            .contains("release candidate")
    );
    let id = json!({"task_id": "release candidate", "agent": "claude"});
    call(&b, "forge_claim_task", id).unwrap();

    let home = root.path().join("home");
    let pods = home.join(".config/cosmux/pods");
    std::fs::create_dir_all(&pods).unwrap();
    std::fs::write(
        pods.join("Release Notes.yaml"),
        "name: Release Notes\nwindows:\n  - name: main\n    panes:\n      - command: x\n",
    )
    .unwrap();
    let heartbeat = root.path().join("heartbeat.sh");
    std::fs::write(&heartbeat, "  [\"Release Notes:main.0\"]=1\n").unwrap();
    let output = common::forge()
        .env("HOME", &home)
        .args(["pod", "preflight", "--against", heartbeat.to_str().unwrap()])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(said.contains("all 1 target(s) covered"), "{said}");
}

/// `SPEC.md`, `CHANGELOG.md` and the files `forge sync` writes are in the project root, not below
/// `.forge/`. One that is a link out of the project is neither read nor written.
#[cfg(unix)]
#[test]
fn a_root_file_that_links_out_of_the_project_is_left_alone() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = projects();
    let a = root.path().join("a");
    let outside = root.path().join("outside.md");
    std::fs::write(&outside, "# Outside\n\n## Build the OUTSIDE-TEXT feature\n").unwrap();
    let forge = |args: &[&str]| {
        // `claude`, `codex` and `agy` that do nothing, so that sync writes all three files.
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for tool in ["claude", "codex", "agy"] {
            std::fs::write(bin.join(tool), "#!/bin/sh\necho 1.0.0\n").unwrap();
            let mode = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(bin.join(tool), mode).unwrap();
        }
        let output = common::forge()
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("HOME", root.path().join("home"))
            .args(["--project", a.to_str().unwrap()])
            .args(args)
            .output()
            .unwrap();
        let said = [output.stdout, output.stderr].concat();
        let said = String::from_utf8_lossy(&said).into_owned();
        (output.status.success(), said)
    };
    let untouched = |after: &str| {
        let text = std::fs::read_to_string(&outside).unwrap();
        assert!(text.ends_with("OUTSIDE-TEXT feature\n") && text.starts_with("# Outside"));
        for (path, content) in files(&a.join(".forge")) {
            let content = String::from_utf8_lossy(&content).into_owned();
            assert!(!content.contains("OUTSIDE-TEXT"), "{after}: {path:?}");
        }
    };

    // The first link is found on its own; each command then meets only the link it opens.
    symlink(&outside, a.join("SPEC.md")).unwrap();
    let health = call(&a, "forge_get_health", json!({})).unwrap();
    assert!(health.contains("SPEC.md was not read"), "{health}");
    let drift = call(&a, "forge_check_drift", json!({})).unwrap();
    assert!(!drift.contains("OUTSIDE-TEXT"), "{drift}");
    let (ok, said) = forge(&["plan", "--generate"]);
    assert!(!ok && said.contains("--spec"), "{said}");
    untouched("plan with SPEC.md");
    std::fs::remove_file(a.join("SPEC.md")).unwrap();

    std::fs::create_dir(a.join("docs")).unwrap();
    for name in ["README.md", "NOTES.md", "go.mod", "docs/more.md"] {
        symlink(&outside, a.join(name)).unwrap();
        let (_, said) = forge(&["plan", "--generate"]);
        assert!(said.contains("Skipped") && said.contains(name), "{said}");
        untouched(name);
        std::fs::remove_file(a.join(name)).unwrap();
    }

    for name in ["CLAUDE.md", "AGENTS.md", "ANTIGRAVITY.md"] {
        std::fs::remove_file(a.join(name)).ok();
        symlink(&outside, a.join(name)).unwrap();
        let before = files(&a);
        let (ok, said) = forge(&["sync"]);
        assert!(!ok && said.contains(name), "{said}");
        untouched(name);
        assert_eq!(files(&a), before, "sync stopped halfway at {name}");
        std::fs::remove_file(a.join(name)).unwrap();
    }

    symlink(&outside, a.join("CHANGELOG.md")).unwrap();
    for args in [&["ship"][..], &["ship", "--dry-run"]] {
        let (ok, said) = forge(args);
        assert!(!ok && said.contains("CHANGELOG.md"), "{said}");
        untouched("ship");
    }
    std::fs::remove_file(a.join("CHANGELOG.md")).unwrap();

    // The release check does not take a crate's name from another project either.
    std::fs::write(
        a.join("Cargo.lock"),
        "[[package]]\nname = \"x\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    let manifest = root.path().join("Cargo.toml");
    std::fs::write(&manifest, "[package]\nname = \"x\"\nversion = \"1.0.0\"\n").unwrap();
    symlink(&manifest, a.join("Cargo.toml")).unwrap();
    let (_, said) = forge(&["doctor"]);
    assert!(said.contains("cannot resolve the crate name"), "{said}");
    for name in ["Cargo.lock", "Cargo.toml"] {
        std::fs::remove_file(a.join(name)).unwrap();
    }

    // A link that stays in the project works, and so does a file the user names.
    std::fs::remove_file(a.join("AGENTS.md")).ok();
    symlink("CLAUDE.md", a.join("AGENTS.md")).unwrap();
    let (ok, said) = forge(&["sync"]);
    assert!(ok, "{said}");
    let (ok, said) = forge(&["plan", "--generate", "--spec", outside.to_str().unwrap()]);
    assert!(ok, "{said}");
}
