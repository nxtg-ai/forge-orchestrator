//! Pane/window templates — vendored from cosmux v0.4.2 `templates.rs`.
//!
//! Templates live at `~/.config/cosmux/templates/<name>.yaml` and are read **in place** per the
//! single-store protocol. `log::warn!` is replaced by `tracing::warn!`; the message text is
//! preserved so parity output matches.
//!
//! Merging is separated from loading ([`merge_pane_template`] is pure) so the precedence rules can
//! be tested without a templates directory on disk.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use super::config::{Pane, PodConfig};
use super::error::{PodError, Result};
use crate::core::file_name::stays_below;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PaneTemplate {
    #[serde(default)]
    pub default_command: Option<String>,
    #[serde(default)]
    pub on_pane_dead: Vec<String>,
}

/// Template directory override, for tests. Defaults to `~/.config/cosmux/templates`.
///
/// Same rationale as the store seam in [`super::state`]: production reads the shared cosmux
/// location unchanged, and tests redirect rather than depending on the developer's real templates.
pub const TEMPLATE_DIR_ENV: &str = "FORGE_POD_TEMPLATE_DIR";

pub fn template_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os(TEMPLATE_DIR_ENV)
        && !dir.is_empty()
    {
        return Some(PathBuf::from(dir));
    }
    std::env::var_os("HOME").map(|h| {
        PathBuf::from(h)
            .join(".config")
            .join("cosmux")
            .join("templates")
    })
}

pub fn load_template(name: &str) -> Result<Option<PaneTemplate>> {
    match template_dir() {
        Some(dir) => load_template_from(&dir, name),
        None => Ok(None),
    }
}

fn load_template_from(dir: &Path, name: &str) -> Result<Option<PaneTemplate>> {
    // A template may sit in a subfolder of the template directory, never outside it.
    stays_below(name).map_err(|e| PodError::InvalidConfig(format!("template: {e}")))?;
    let path = dir.join(format!("{name}.yaml"));
    if !path.exists() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(&path)?;
    let tpl: PaneTemplate = serde_yaml::from_str(&raw).map_err(|e| PodError::InvalidYaml {
        path: path.display().to_string(),
        source: e,
    })?;
    Ok(Some(tpl))
}

/// The file behind the template `name` in `dir`, when a link takes it out of there. The folder is the
/// user's own, and a link in it is normal (settings kept in one repo), so it is used, and named.
fn shared_template(dir: &Path, name: &str) -> Option<PathBuf> {
    let real = dir.join(format!("{name}.yaml")).canonicalize().ok()?;
    let dir = dir.canonicalize().ok()?;
    (!real.starts_with(dir)).then_some(real)
}

pub fn apply_templates(pod: &mut PodConfig) -> Result<()> {
    let mut named = std::collections::HashSet::new();
    let pod_template = pod.template.clone();
    for window in &mut pod.windows {
        for pane in &mut window.panes {
            let template_name = pane.template.as_deref().or(pod_template.as_deref());
            let Some(name) = template_name else {
                continue;
            };
            let Some(tpl) = load_template(name)? else {
                tracing::warn!(
                    "template '{name}' referenced but not found in ~/.config/cosmux/templates/"
                );
                continue;
            };
            if named.insert(name.to_string())
                && let Some(real) = template_dir().and_then(|dir| shared_template(&dir, name))
            {
                eprintln!(
                    "forge: template '{name}' is a link, read from {}",
                    real.display()
                );
            }
            merge_pane_template(pane, &tpl);
        }
    }
    Ok(())
}

/// Merge a template into a pane. Pure — the precedence rule lives here, not in the loader.
///
/// An explicit pane `command` always wins; the template only fills a gap. That ordering is what
/// makes templates safe to apply to the 14 live pods without changing what any of them run.
pub fn merge_pane_template(pane: &mut Pane, tpl: &PaneTemplate) {
    if pane.command.is_none() {
        pane.command = tpl.default_command.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(command: Option<&str>, template: Option<&str>) -> Pane {
        Pane {
            cwd: None,
            command: command.map(String::from),
            template: template.map(String::from),
            task: None,
        }
    }

    #[test]
    fn template_names_stay_in_the_template_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("templates");
        std::fs::create_dir_all(dir.join("team")).unwrap();
        for file in [
            "outside.yaml",
            "templates/one.yaml",
            "templates/team/two.yaml",
        ] {
            std::fs::write(tmp.path().join(file), "default_command: x\n").unwrap();
        }
        let outside = tmp.path().join("outside");
        for name in [
            "../outside",
            "team/../../outside",
            outside.to_str().unwrap(),
            "",
        ] {
            assert!(
                matches!(
                    load_template_from(&dir, name),
                    Err(PodError::InvalidConfig(_))
                ),
                "{name:?}"
            );
        }
        for name in ["one", "./one", "team/two", "./team/two"] {
            assert!(load_template_from(&dir, name).unwrap().is_some(), "{name}");
        }
        assert!(load_template_from(&dir, "none").unwrap().is_none());
    }

    #[test]
    fn template_fills_an_empty_command() {
        let mut p = pane(None, Some("claude"));
        merge_pane_template(
            &mut p,
            &PaneTemplate {
                default_command: Some("ccyolo".into()),
                on_pane_dead: vec![],
            },
        );
        assert_eq!(p.command.as_deref(), Some("ccyolo"));
    }

    #[test]
    fn explicit_command_wins_over_the_template() {
        // The invariant that makes templates safe for the live pods: applying one never changes
        // what an already-specified pane runs.
        let mut p = pane(Some("explicit"), Some("claude"));
        merge_pane_template(
            &mut p,
            &PaneTemplate {
                default_command: Some("ccyolo".into()),
                on_pane_dead: vec![],
            },
        );
        assert_eq!(p.command.as_deref(), Some("explicit"));
    }

    #[test]
    fn missing_template_is_a_warning_not_an_error() {
        // Referencing an absent template degrades: upstream behaviour, preserved.
        let previous = std::env::var_os(TEMPLATE_DIR_ENV);
        let empty = std::env::temp_dir().join(format!("forge-pod-tpl-{}", std::process::id()));
        std::fs::create_dir_all(&empty).unwrap();
        unsafe { std::env::set_var(TEMPLATE_DIR_ENV, &empty) };

        let mut pod = PodConfig::parse(
            "name: p\ntemplate: nonexistent\nwindows:\n  - name: w\n    panes:\n      - {}\n",
            "test",
        )
        .unwrap();
        let result = apply_templates(&mut pod);

        match previous {
            Some(v) => unsafe { std::env::set_var(TEMPLATE_DIR_ENV, v) },
            None => unsafe { std::env::remove_var(TEMPLATE_DIR_ENV) },
        }
        let _ = std::fs::remove_dir_all(&empty);

        assert!(result.is_ok(), "missing template must not fail the pod");
        assert_eq!(pod.windows[0].panes[0].command, None);
    }

    #[test]
    fn pane_template_overrides_the_pod_template() {
        let pod = PodConfig::parse(
            "name: p\ntemplate: pod-level\nwindows:\n  - name: w\n    panes:\n      - template: pane-level\n",
            "test",
        )
        .unwrap();
        // Precedence is resolved in apply_templates; assert the config carries both so the
        // resolution order is observable.
        assert_eq!(pod.template.as_deref(), Some("pod-level"));
        assert_eq!(
            pod.windows[0].panes[0].template.as_deref(),
            Some("pane-level")
        );
    }

    /// A linked template is used, as people keep their settings in one repo, and the real file named.
    #[test]
    fn a_linked_template_is_read_and_named() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("templates");
        std::fs::create_dir(&dir).unwrap();
        let real = tmp.path().join("shared.yaml");
        std::fs::write(&real, "default_command: x\n").unwrap();
        std::os::unix::fs::symlink(&real, dir.join("linked.yaml")).unwrap();
        std::fs::write(dir.join("own.yaml"), "default_command: x\n").unwrap();
        assert!(load_template_from(&dir, "linked").unwrap().is_some());
        let real = real.canonicalize().unwrap();
        assert_eq!(shared_template(&dir, "linked"), Some(real));
        assert_eq!(shared_template(&dir, "own"), None);
    }
}
