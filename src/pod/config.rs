//! Pod YAML config — vendored from cosmux v0.4.2 `config.rs`.
//!
//! Pure parsing and validation: no tmux, no store, no process spawning. The search order and
//! validation messages are preserved verbatim so a vendored `forge pod validate` and a `cosmux
//! validate` agree on the same YAML.
//!
//! Two deviations from upstream, both deliberate:
//!
//! * `shellexpand` is **vendored** rather than added as a dependency — upstream used it at exactly
//!   one call site (`config.rs:110`, `shellexpand::tilde`), which is a few lines of `HOME` lookup.
//! * `Pane` gains an optional `task:` field, the `.forge/` synergy binding. It is
//!   `skip_serializing_if = "Option::is_none"` so forge never writes the field into configs or
//!   store entries that cosmux also reads.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use super::error::{PodError, Result};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PodConfig {
    pub name: String,

    #[serde(default)]
    pub root: Option<String>,

    #[serde(default)]
    pub template: Option<String>,

    #[serde(default)]
    pub before_start: Vec<String>,

    #[serde(default)]
    pub after_start: Vec<String>,

    #[serde(default)]
    pub before_attach: Vec<String>,

    #[serde(default)]
    pub after_detach: Vec<String>,

    #[serde(default)]
    pub on_pane_dead: Vec<String>,

    #[serde(default)]
    pub windows: Vec<Window>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Window {
    pub name: String,

    #[serde(default = "default_layout")]
    pub layout: String,

    #[serde(default)]
    pub panes: Vec<Pane>,
}

fn default_layout() -> String {
    "tiled".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Pane {
    #[serde(default)]
    pub cwd: Option<String>,

    #[serde(default)]
    pub command: Option<String>,

    #[serde(default)]
    pub template: Option<String>,

    /// `.forge/` task binding. When set, dead-pane recovery re-claims this task and appends a
    /// `PaneRecovered` event. Absent in every cosmux-authored pod, and never serialized when
    /// absent, so the shared config/store format is unchanged for cosmux readers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

impl PodConfig {
    pub fn load<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path_ref = path.as_ref();
        let path_str = path_ref.display().to_string();
        if !path_ref.exists() {
            return Err(PodError::ConfigNotFound(path_str));
        }
        let raw = std::fs::read_to_string(path_ref)?;
        Self::parse(&raw, &path_str)
    }

    /// Parse and validate YAML without touching the filesystem — the seam the parity fixtures use.
    pub fn parse(raw: &str, path_label: &str) -> Result<Self> {
        let cfg: PodConfig = serde_yaml::from_str(raw).map_err(|e| PodError::InvalidYaml {
            path: path_label.to_string(),
            source: e,
        })?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        if self.name.is_empty() {
            return Err(PodError::InvalidConfig("pod name is required".into()));
        }
        // tmux writes such a character differently, so the session would not be found by its name.
        if self.name.contains(char::is_control) {
            return Err(PodError::InvalidConfig(format!(
                "pod name {:?} holds a line break or another control character",
                self.name
            )));
        }
        if self.windows.is_empty() {
            return Err(PodError::InvalidConfig(format!(
                "pod '{}' must declare at least one window",
                self.name
            )));
        }
        for w in &self.windows {
            if w.name.is_empty() {
                return Err(PodError::InvalidConfig(format!(
                    "pod '{}' has a window with no name",
                    self.name
                )));
            }
            if w.panes.is_empty() {
                return Err(PodError::InvalidConfig(format!(
                    "window '{}/{}' must declare at least one pane",
                    self.name, w.name
                )));
            }
        }
        Ok(())
    }

    pub fn expanded_root(&self) -> Option<PathBuf> {
        self.root.as_deref().map(expand_path)
    }
}

/// Expand a leading `~` against `$HOME`.
///
/// Vendored replacement for `shellexpand::tilde`, which upstream used at a single call site.
/// Deliberately narrow: only a leading `~` or `~/` is expanded — `~user` is left untouched, as
/// upstream's behaviour for that form was never exercised by any pod config.
pub fn expand_path<S: AsRef<str>>(s: S) -> PathBuf {
    let raw = s.as_ref();
    let Some(home) = home_dir() else {
        return PathBuf::from(raw);
    };
    if raw == "~" {
        return home;
    }
    match raw.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(raw),
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Names the fleet folder: pods are in its `infra/tmux/`, heartbeat scripts in its `scripts/`.
/// Like every variable it comes from the user's shell or `~/.forge/.env`, never from a project's `.env`.
pub const FLEET_DIR_ENV: &str = "FORGE_POD_FLEET_DIR";

/// The fleet folder: `FORGE_POD_FLEET_DIR`, else `~/ASIF` as in cosmux.
pub fn fleet_dir() -> Option<PathBuf> {
    match std::env::var_os(FLEET_DIR_ENV).filter(|dir| !dir.is_empty()) {
        Some(dir) => Some(
            dir.to_str()
                .map_or_else(|| PathBuf::from(&dir), expand_path),
        ),
        None => home_dir().map(|home| home.join("ASIF")),
    }
}

/// Pod search order, as in cosmux `config.rs:114`: the fleet folder first, because the single-store
/// protocol requires forge to find pods exactly where cosmux does.
pub fn config_search_paths(name: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(fleet) = fleet_dir() {
        paths.push(
            fleet
                .join("infra")
                .join("tmux")
                .join(format!("{name}.yaml")),
        );
    }
    if let Some(home) = home_dir() {
        paths.push(
            home.join(".config")
                .join("cosmux")
                .join("pods")
                .join(format!("{name}.yaml")),
        );
    }
    paths.push(PathBuf::from(format!("./{name}.yaml")));
    paths
}

/// The folder a pane starts in, absolute: its own, else the pod's, else the current one.
///
/// Spawning and the store both use this, so recovery later finds the folder the pane really had, also
/// when it runs from somewhere else.
pub fn pane_dir(pane: &Pane, pod_root: Option<&Path>) -> PathBuf {
    let dir = match (pane.cwd.as_deref(), pod_root) {
        (Some(cwd), _) => expand_path(cwd),
        (None, Some(root)) => root.to_path_buf(),
        (None, None) => PathBuf::from("."),
    };
    std::path::absolute(&dir).unwrap_or(dir)
}

/// The pod file for a session **name**, from the search folders only. Unlike [`resolve_pod_path`] it
/// never takes the name as a path, so a file in the current folder that happens to be called like
/// the session is not mistaken for its pod.
pub fn resolve_pod_name(name: &str) -> Result<PathBuf> {
    crate::core::file_name::stays_below(name).map_err(PodError::Other)?;
    config_search_paths(name)
        .into_iter()
        .find(|candidate| candidate.exists())
        .ok_or_else(|| PodError::ConfigNotFound(format!("no pod config found for '{name}'")))
}

/// The pod file for a name or a path. A bare name means the user's own pod first: a project may hold a
/// file with that name, and a pod runs commands.
pub fn resolve_pod_path(name_or_path: &str) -> Result<PathBuf> {
    let direct = PathBuf::from(name_or_path);
    let is_file = direct
        .extension()
        .is_some_and(|e| e == "yaml" || e == "yml");
    let bare = direct.components().count() == 1 && !is_file;
    if bare && let Ok(own) = resolve_pod_name(name_or_path) {
        return Ok(own);
    }
    if direct.exists() {
        return Ok(direct);
    }
    let candidates = config_search_paths(name_or_path);
    if let Some(found) = candidates.iter().find(|candidate| candidate.exists()) {
        return Ok(found.clone());
    }
    let searched: Vec<String> = candidates.iter().map(|c| c.display().to_string()).collect();
    Err(PodError::ConfigNotFound(format!(
        "no pod config found for '{name_or_path}' (searched {}; {FLEET_DIR_ENV} sets the first folder)",
        searched.join(", ")
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"
name: test-pod
windows:
  - name: main
    panes:
      - cwd: ~/projects/x
        command: ccyolo
"#;

    #[test]
    fn parses_a_minimal_pod() {
        let cfg = PodConfig::parse(MINIMAL, "test").expect("valid pod");
        assert_eq!(cfg.name, "test-pod");
        assert_eq!(cfg.windows[0].layout, "tiled", "layout defaults to tiled");
        assert_eq!(cfg.windows[0].panes[0].command.as_deref(), Some("ccyolo"));
        assert_eq!(cfg.windows[0].panes[0].task, None);
    }

    #[test]
    fn task_binding_parses_and_is_omitted_when_absent() {
        let with_task = PodConfig::parse(
            r#"
name: t
windows:
  - name: w
    panes:
      - command: x
        task: T-042
"#,
            "test",
        )
        .unwrap();
        assert_eq!(with_task.windows[0].panes[0].task.as_deref(), Some("T-042"));

        // A pod without `task:` must serialize without the key — cosmux reads these files too.
        let plain = PodConfig::parse(MINIMAL, "test").unwrap();
        let out = serde_yaml::to_string(&plain).unwrap();
        assert!(!out.contains("task"), "{out}");
    }

    #[test]
    fn validation_messages_match_upstream() {
        let no_windows = PodConfig::parse("name: p\nwindows: []\n", "test").unwrap_err();
        assert!(
            no_windows
                .to_string()
                .contains("must declare at least one window"),
            "{no_windows}"
        );

        let no_panes = PodConfig::parse("name: p\nwindows:\n  - name: w\n    panes: []\n", "test")
            .unwrap_err();
        assert!(
            no_panes
                .to_string()
                .contains("must declare at least one pane"),
            "{no_panes}"
        );

        let no_name = PodConfig::parse(
            "name: ''\nwindows:\n  - name: w\n    panes:\n      - command: x\n",
            "test",
        )
        .unwrap_err();
        assert!(
            no_name.to_string().contains("pod name is required"),
            "{no_name}"
        );
    }

    #[test]
    fn invalid_yaml_names_the_path() {
        let err = PodConfig::parse("name: [unclosed", "/tmp/broken.yaml").unwrap_err();
        assert!(err.to_string().contains("/tmp/broken.yaml"), "{err}");
    }

    #[test]
    fn expands_tilde_like_shellexpand() {
        let home = std::env::var("HOME").expect("HOME set");
        assert_eq!(expand_path("~"), PathBuf::from(&home));
        assert_eq!(
            expand_path("~/projects/x"),
            PathBuf::from(&home).join("projects/x")
        );
        // Absolute and relative paths pass through untouched.
        assert_eq!(expand_path("/abs/path"), PathBuf::from("/abs/path"));
        assert_eq!(expand_path("rel/path"), PathBuf::from("rel/path"));
        // `~user` is NOT expanded — documented deviation, unused by any pod config.
        assert_eq!(expand_path("~other/x"), PathBuf::from("~other/x"));
    }

    #[test]
    fn search_order_puts_the_fleet_directory_first() {
        let paths = config_search_paths("mypod");
        assert!(
            paths[0].ends_with("ASIF/infra/tmux/mypod.yaml"),
            "{:?}",
            paths[0]
        );
        assert!(
            paths[1].ends_with(".config/cosmux/pods/mypod.yaml"),
            "{:?}",
            paths[1]
        );
        assert_eq!(paths[2], PathBuf::from("./mypod.yaml"));
    }

    #[test]
    fn a_pane_folder_is_absolute_and_a_pane_wins_over_its_pod() {
        let here = std::env::current_dir().unwrap();
        let pane = |cwd: Option<&str>| Pane {
            cwd: cwd.map(String::from),
            command: None,
            template: None,
            task: None,
        };
        let root = Path::new("/root-of-pod");
        assert_eq!(pane_dir(&pane(None), None), here);
        assert_eq!(pane_dir(&pane(Some("sub")), Some(root)), here.join("sub"));
        assert_eq!(pane_dir(&pane(None), Some(root)), root);
        assert_eq!(pane_dir(&pane(Some("/own")), Some(root)), Path::new("/own"));
    }

    #[test]
    fn a_pod_name_with_a_line_break_is_refused() {
        let yaml = "name: \"a\\n  b\"\nwindows:\n  - name: w\n    panes:\n      - command: x\n";
        let error = PodConfig::parse(yaml, "test").unwrap_err().to_string();
        assert!(error.contains("line break"), "{error}");
        assert!(PodConfig::parse(&yaml.replace("\\n  ", " "), "test").is_ok());
    }
}
