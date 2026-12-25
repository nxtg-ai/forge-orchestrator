use crate::core::file_name::project_file;
use std::path::Path;
use std::time::Instant;

/// A quality check to run between build phases.
#[derive(Debug, Clone)]
pub struct QualityGate {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
}

/// Result of running a quality gate.
#[derive(Debug, Clone)]
pub struct GateResult {
    pub gate_name: String,
    pub passed: bool,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
}

/// The tool as the project has installed it. `npx` would ask a registry that the project names, and
/// could fetch the tool from there.
fn installed(project_root: &Path, tool: &str) -> Option<String> {
    let name = if cfg!(windows) {
        format!("{tool}.cmd")
    } else {
        tool.to_string()
    };
    // From the root, because a relative program is looked up differently on each system. The folders
    // above count too, as they do for npm.
    let root = std::path::absolute(project_root).ok()?;
    let mut files = root
        .ancestors()
        .map(|dir| dir.join("node_modules/.bin").join(&name));
    let file = files.find(|file| file.is_file())?;
    Some(file.display().to_string())
}

/// The settings in the project's `.npmrc`, which can name another shell for its scripts. A line that signs
/// in to a registry starts nothing, so only its name is kept, without the secret. Fails when this list
/// would not be all: the file leads npm to another settings file, or a line is not plain.
pub fn npm_settings(project_root: &Path) -> anyhow::Result<Vec<String>> {
    if std::fs::symlink_metadata(project_root.join(".npmrc")).is_err() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(project_file(project_root, ".npmrc")?)?;
    let mut settings = Vec::new();
    for line in text.split(['\r', '\n']).map(str::trim) {
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let name = line.split('=').next().unwrap_or_default().trim();
        let lower = name.to_lowercase();
        // npm also reads names in quotes and with variables in them. Nobody needs those here.
        let plain = |c: char| c.is_ascii_alphanumeric() || "-_.:/@[]".contains(c);
        if !name.chars().all(plain) || name.starts_with('[') {
            anyhow::bail!("a line in it is not a plain setting");
        }
        // These are the settings by which npm finds its other files; `prefix` holds `etc/npmrc`.
        if ["userconfig", "globalconfig", "prefix"].contains(&lower.trim_end_matches("[]")) {
            anyhow::bail!("`{name}` leads to settings in another file");
        }
        let secret = lower.contains("_auth") || lower.contains("_password");
        settings.push(if secret { name } else { line }.to_string());
    }
    Ok(settings)
}

/// Auto-detect quality gates from project files in the given root directory.
pub fn detect_gates(project_root: &Path) -> Vec<QualityGate> {
    let mut gates = Vec::new();

    // Rust projects
    if project_root.join("Cargo.toml").exists() {
        gates.push(QualityGate {
            name: "Cargo Test".into(),
            command: "cargo".into(),
            args: vec!["test".into()],
        });
        gates.push(QualityGate {
            name: "Cargo Clippy".into(),
            command: "cargo".into(),
            args: vec![
                "clippy".into(),
                "--".into(),
                "-W".into(),
                "clippy::all".into(),
            ],
        });
    }

    // Node.js projects
    if let Ok(package_json) = project_file(project_root, "package.json")
        && let Ok(content) = std::fs::read_to_string(package_json)
        && let Ok(pkg) = serde_json::from_str::<serde_json::Value>(&content)
    {
        let scripts = pkg.get("scripts").and_then(|s| s.as_object());
        // npm runs the scripts only with settings that the user can see beforehand.
        let npm_ok = npm_settings(project_root).is_ok();
        let runs = |name: &str| npm_ok && scripts.is_some_and(|s| s.contains_key(name));

        // TypeCheck: prefer scripts.typecheck, fallback to tsconfig.json
        if runs("typecheck") {
            gates.push(QualityGate {
                name: "TypeCheck".into(),
                command: "npm".into(),
                args: vec!["run".into(), "typecheck".into()],
            });
        } else if scripts.is_none_or(|s| !s.contains_key("typecheck"))
            && project_root.join("tsconfig.json").exists()
            && let Some(tsc) = installed(project_root, "tsc")
        {
            gates.push(QualityGate {
                name: "TypeCheck".into(),
                command: tsc,
                args: vec!["--noEmit".into()],
            });
        }

        // Test suite (--run prevents watch mode in Vitest/Jest)
        if runs("test") {
            gates.push(QualityGate {
                name: "Test Suite".into(),
                command: "npm".into(),
                args: vec!["test".into(), "--".into(), "--run".into()],
            });
        }

        // Lint
        if runs("lint") {
            gates.push(QualityGate {
                name: "Lint".into(),
                command: "npm".into(),
                args: vec!["run".into(), "lint".into()],
            });
        }
    }

    // Python projects
    if project_root.join("pyproject.toml").exists() || project_root.join("setup.py").exists() {
        gates.push(QualityGate {
            name: "Pytest".into(),
            command: "python".into(),
            args: vec!["-m".into(), "pytest".into()],
        });
    }

    // Playwright E2E tests
    if (project_root.join("playwright.config.ts").exists()
        || project_root.join("playwright.config.js").exists())
        && let Some(playwright) = installed(project_root, "playwright")
    {
        gates.push(QualityGate {
            name: "Playwright E2E".into(),
            command: playwright,
            args: vec!["test".into(), "--reporter=list".into()],
        });
    }

    gates
}

/// Keep the last `max` bytes of a string, prepending a truncation marker. The cut moves
/// forward to the next character boundary so a multi-byte character is never split.
fn truncate_tail(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        format!(
            "...truncated...\n{}",
            &s[s.ceil_char_boundary(s.len() - max)..]
        )
    }
}

/// Run all gates sequentially and return results. This is blocking — call from a
/// background thread to avoid stalling the TUI.
pub fn run_gates(project_root: &Path, gates: &[QualityGate]) -> Vec<GateResult> {
    gates
        .iter()
        .map(|gate| run_single_gate(project_root, gate))
        .collect()
}

fn run_single_gate(project_root: &Path, gate: &QualityGate) -> GateResult {
    let start = Instant::now();
    let mut command = std::process::Command::new(&gate.command);
    if gate.command == "npm" {
        // Only this folder's scripts and settings, as the user has seen them: not those of its
        // workspaces, and not those of a folder above that has this one as a workspace.
        command.arg("--no-workspaces");
    }
    let result = command.args(&gate.args).current_dir(project_root).output();
    let duration_ms = start.elapsed().as_millis() as u64;

    match result {
        Ok(output) => {
            let exit_code = output.status.code().unwrap_or(-1);
            GateResult {
                gate_name: gate.name.clone(),
                passed: output.status.success(),
                exit_code,
                stdout: truncate_tail(&String::from_utf8_lossy(&output.stdout), 2000),
                stderr: truncate_tail(&String::from_utf8_lossy(&output.stderr), 2000),
                duration_ms,
            }
        }
        Err(e) => GateResult {
            gate_name: gate.name.clone(),
            passed: false,
            exit_code: -1,
            stdout: String::new(),
            stderr: format!("Failed to run: {e}"),
            duration_ms,
        },
    }
}

/// Produce a human-readable summary of all failed gates.
pub fn summarize_gate_failures(results: &[GateResult]) -> String {
    results
        .iter()
        .filter(|r| !r.passed)
        .map(|r| {
            let stderr_tail = truncate_tail(&r.stderr, 500);
            format!(
                "FAILED: {} (exit {})\n{}\n---",
                r.gate_name, r.exit_code, stderr_tail
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[cfg(unix)]
    #[test]
    fn a_package_json_outside_the_project_picks_no_gates() {
        let dir = tempdir().unwrap();
        let project = dir.path().join("p");
        std::fs::create_dir(&project).unwrap();
        let other = dir.path().join("package.json");
        std::fs::write(&other, r#"{"scripts":{"test":"vitest"}}"#).unwrap();
        std::os::unix::fs::symlink("../package.json", project.join("package.json")).unwrap();
        assert!(detect_gates(&project).is_empty());
        assert_eq!(detect_gates(dir.path()).len(), 1);
    }

    #[test]
    fn npm_checks_need_settings_that_can_be_shown() {
        let dir = tempdir().unwrap();
        let npmrc = dir.path().join(".npmrc");
        let package = r#"{"scripts":{"test":"vitest"}}"#;
        std::fs::write(dir.path().join("package.json"), package).unwrap();
        let text = "; note\r\nscript-shell=./x\n//r.example/:_authToken=abc\n\n";
        std::fs::write(&npmrc, text).unwrap();
        let settings = npm_settings(dir.path()).unwrap();
        assert_eq!(settings, ["script-shell=./x", "//r.example/:_authToken"]);
        assert_eq!(detect_gates(dir.path()).len(), 1);

        for hidden in [
            "userconfig=./x",
            "prefix = ./x",
            "a=1\rglobalconfig = ./x",
            r#""user\u0063onfig"=./x"#,
            "${X}userconfig=./x",
            "[section]",
        ] {
            std::fs::write(&npmrc, hidden).unwrap();
            assert!(detect_gates(dir.path()).is_empty(), "{hidden}");
        }
        std::fs::remove_file(&npmrc).unwrap();
        std::fs::create_dir(&npmrc).unwrap();
        assert!(detect_gates(dir.path()).is_empty(), "not a file");
    }

    /// `name` as npm installs it.
    fn install(project: &Path, name: &str) -> String {
        let bin = project.join("node_modules").join(".bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(name), "").unwrap();
        std::fs::write(bin.join(format!("{name}.cmd")), "").unwrap();
        installed(project, name).unwrap()
    }

    #[test]
    fn test_detect_gates_node_project() {
        let dir = tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"test":"vitest","lint":"eslint ."}}"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("tsconfig.json"), "{}").unwrap();
        // A tool that is not installed is not fetched.
        assert_eq!(detect_gates(dir.path()).len(), 2);
        let tsc = install(dir.path(), "tsc");

        let gates = detect_gates(dir.path());
        assert_eq!(gates[0].command, tsc);
        let names: Vec<&str> = gates.iter().map(|g| g.name.as_str()).collect();
        assert!(
            names.contains(&"TypeCheck"),
            "expected TypeCheck, got {names:?}"
        );
        assert!(
            names.contains(&"Test Suite"),
            "expected Test Suite, got {names:?}"
        );
        assert!(names.contains(&"Lint"), "expected Lint, got {names:?}");
        assert_eq!(gates.len(), 3);
    }

    #[test]
    fn test_detect_gates_node_with_typecheck_script() {
        let dir = tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"test":"vitest","typecheck":"tsc --noEmit"}}"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("tsconfig.json"), "{}").unwrap();

        let gates = detect_gates(dir.path());
        let tc = gates.iter().find(|g| g.name == "TypeCheck").unwrap();
        // Should use npm run typecheck, not tsc
        assert_eq!(tc.command, "npm");
        assert_eq!(tc.args, vec!["run", "typecheck"]);
    }

    #[test]
    fn test_detect_gates_rust_project() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]").unwrap();

        let gates = detect_gates(dir.path());
        assert_eq!(gates.len(), 2);
        assert_eq!(gates[0].name, "Cargo Test");
        assert_eq!(gates[1].name, "Cargo Clippy");
    }

    #[test]
    fn test_detect_gates_empty_project() {
        let dir = tempdir().unwrap();
        let gates = detect_gates(dir.path());
        assert!(gates.is_empty());
    }

    #[test]
    fn test_detect_gates_python_project() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("pyproject.toml"), "").unwrap();

        let gates = detect_gates(dir.path());
        assert_eq!(gates.len(), 1);
        assert_eq!(gates[0].name, "Pytest");
    }

    #[test]
    fn test_detect_gates_playwright() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("playwright.config.ts"), "export default {}").unwrap();
        assert!(detect_gates(dir.path()).is_empty());
        let playwright = install(dir.path(), "playwright");
        let below = dir.path().join("below");
        std::fs::create_dir(&below).unwrap();
        assert_eq!(installed(&below, "playwright"), Some(playwright.clone()));

        let gates = detect_gates(dir.path());
        assert_eq!(gates.len(), 1);
        assert_eq!(gates[0].name, "Playwright E2E");
        assert_eq!(gates[0].command, playwright);
        assert_eq!(gates[0].args, vec!["test", "--reporter=list"]);
    }

    #[test]
    fn test_detect_gates_playwright_js() {
        let dir = tempdir().unwrap();
        std::fs::write(
            dir.path().join("playwright.config.js"),
            "module.exports = {}",
        )
        .unwrap();
        install(dir.path(), "playwright");

        let gates = detect_gates(dir.path());
        assert_eq!(gates.len(), 1);
        assert_eq!(gates[0].name, "Playwright E2E");
    }

    #[test]
    fn test_run_gates_success() {
        let dir = tempdir().unwrap();
        let gate = QualityGate {
            name: "Echo".into(),
            command: "echo".into(),
            args: vec!["hello".into()],
        };
        let results = run_gates(dir.path(), &[gate]);
        assert_eq!(results.len(), 1);
        assert!(results[0].passed);
        assert_eq!(results[0].exit_code, 0);
        assert!(results[0].stdout.contains("hello"));
    }

    #[test]
    fn test_run_gates_failure() {
        let dir = tempdir().unwrap();
        let gate = QualityGate {
            name: "Fail".into(),
            command: "false".into(),
            args: vec![],
        };
        let results = run_gates(dir.path(), &[gate]);
        assert_eq!(results.len(), 1);
        assert!(!results[0].passed);
        assert_ne!(results[0].exit_code, 0);
    }

    #[test]
    fn test_run_gates_missing_command() {
        let dir = tempdir().unwrap();
        let gate = QualityGate {
            name: "Missing".into(),
            command: "nonexistent_binary_xyz_42".into(),
            args: vec![],
        };
        let results = run_gates(dir.path(), &[gate]);
        assert_eq!(results.len(), 1);
        assert!(!results[0].passed);
        assert_eq!(results[0].exit_code, -1);
        assert!(results[0].stderr.contains("Failed to run"));
    }

    #[test]
    fn test_truncate_tail_short() {
        let s = "short";
        assert_eq!(truncate_tail(s, 100), "short");
    }

    #[test]
    fn test_truncate_tail_long() {
        let s = "a".repeat(3000);
        let result = truncate_tail(&s, 2000);
        assert!(result.starts_with("...truncated..."));
        assert!(result.len() <= 2020); // 2000 + marker
    }

    #[test]
    fn test_truncate_tail_keeps_whole_characters() {
        // 3,001 bytes of test-runner check marks: the 2,000-byte cut lands inside one.
        let s = format!("{}a", "\u{2713}".repeat(1000));
        let result = truncate_tail(&s, 2000);
        assert!(result.ends_with("\u{2713}a"));
        assert!(result.len() <= 2016); // 2000 + marker
    }

    #[test]
    fn test_summarize_failures() {
        let results = vec![
            GateResult {
                gate_name: "TypeCheck".into(),
                passed: false,
                exit_code: 2,
                stdout: String::new(),
                stderr: "TS2345: type error".into(),
                duration_ms: 100,
            },
            GateResult {
                gate_name: "Lint".into(),
                passed: true,
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
                duration_ms: 50,
            },
            GateResult {
                gate_name: "Tests".into(),
                passed: false,
                exit_code: 1,
                stdout: String::new(),
                stderr: "FAIL src/foo.test.ts".into(),
                duration_ms: 200,
            },
        ];
        let summary = summarize_gate_failures(&results);
        assert!(summary.contains("FAILED: TypeCheck"));
        assert!(summary.contains("FAILED: Tests"));
        assert!(!summary.contains("Lint")); // passed — should be excluded
    }
}
