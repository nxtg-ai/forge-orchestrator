use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

/// The path `<dir>/<name>.<ext>`, or an error when `name` could lead out of `dir`.
///
/// Every task, finding and knowledge id goes through here before it becomes part of a path, whether
/// it came from a caller or from a file on disk.
pub fn file_in(dir: &Path, name: &str, ext: &str) -> anyhow::Result<PathBuf> {
    Ok(dir.join(format!("{}.{ext}", stays_below(name)?)))
}

/// `name` itself when joining it to a folder stays below that folder: no `..`, no root, no drive.
/// Anything else a project may already use, such as spaces or a subfolder, is kept.
pub fn stays_below(name: &str) -> anyhow::Result<&str> {
    // Windows reads `.. ` as `..`, so a part of only dots and spaces is refused everywhere.
    let named =
        |part: &std::ffi::OsStr| !part.to_string_lossy().trim_matches(['.', ' ']).is_empty();
    let mut parts = Path::new(name)
        .components()
        .filter(|c| *c != Component::CurDir)
        .peekable();
    if parts.peek().is_none() || !parts.all(|c| matches!(c, Component::Normal(p) if named(p))) {
        anyhow::bail!("invalid name {name:?}: it must stay inside its own folder");
    }
    Ok(name)
}

/// Refuses a project whose `.forge/` is, or holds, a link that leads out of the project.
///
/// Forge reads and writes many fixed and computed names below `.forge/`, and a link among them
/// (a cloned project can carry one) would take any of those somewhere else. The folder an allowed
/// link points to is searched too. What cannot be read is refused. No `.forge/` is fine.
pub fn links_stay_inside(project: &Path) -> anyhow::Result<()> {
    let forge_dir = project.join(".forge");
    match std::fs::symlink_metadata(&forge_dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        found => found?,
    };
    let root = project.canonicalize()?;
    let mut to_check = vec![forge_dir];
    let mut searched = HashSet::new();
    while let Some(path) = to_check.pop() {
        let Some(target) = target_inside(&root, &path) else {
            anyhow::bail!(
                "{} is a link that leads out of this project, or nowhere. Replace it with a real \
                 file or folder, or use --project with the project it belongs to.",
                path.display()
            );
        };
        if !target.is_dir() || !searched.insert(target) {
            continue;
        }
        let entries = std::fs::read_dir(&path)
            .map_err(|e| anyhow::anyhow!("cannot check {} for links: {e}", path.display()))?;
        for entry in entries {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_symlink() || kind.is_dir() {
                to_check.push(entry.path());
            }
        }
    }
    Ok(())
}

/// The path of `name`, a file forge reads or writes in the project itself (`SPEC.md`, `CLAUDE.md`),
/// or an error when a link takes it out of the project. The file does not have to exist.
pub fn project_file(project: &Path, name: impl AsRef<Path>) -> anyhow::Result<PathBuf> {
    let path = project.join(name);
    let root = project.canonicalize()?;
    let to_check = match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => path.parent().unwrap_or(project),
        _ => &path,
    };
    if target_inside(&root, to_check).is_none() {
        anyhow::bail!(
            "{} leads out of this project, or nowhere, through a link. Replace the link with a real \
             file or folder.",
            path.display()
        );
    }
    Ok(path)
}

/// Where `path` leads, if that is inside `root`. A link to something that does not exist yet
/// counts by the nearest folder above it that does.
fn target_inside(root: &Path, path: &Path) -> Option<PathBuf> {
    let target = match path.canonicalize() {
        Ok(target) => target,
        Err(_) => {
            let link = path.parent()?.join(std::fs::read_link(path).ok()?);
            let above = link
                .ancestors()
                .skip(1)
                .find(|a| std::fs::symlink_metadata(a).is_ok())?;
            let missing = link.strip_prefix(above).ok()?;
            // Below a folder that exists, a `..` could still climb out, and the first missing part
            // must be missing, not a second link that leads nowhere.
            if !missing
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
                || std::fs::symlink_metadata(&link).is_ok()
            {
                return None;
            }
            above.canonicalize().ok()?.join(missing)
        }
    };
    target.starts_with(root).then_some(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_stay_below_are_kept() {
        for name in [
            "T-001",
            "K-20260101120000-1a2b3c4d",
            "uncategorized",
            "release candidate",
            ".team-notes",
            "tâche-7",
            "v1..2",
            "sub/folder",
            "./research/",
        ] {
            let path = file_in(Path::new("base"), name, "json").unwrap();
            assert_eq!(path, Path::new("base").join(format!("{name}.json")));
        }
    }

    #[test]
    fn names_that_could_lead_out_are_refused() {
        for name in [
            "",
            ".",
            "./",
            "..",
            "../T-001",
            "a/../../b",
            "a/..",
            "/abs",
            "...",
            ".. ",
            " ",
            "a/.. /b",
        ] {
            assert!(
                file_in(Path::new("base"), name, "json").is_err(),
                "{name:?}"
            );
        }
        #[cfg(windows)]
        for name in ["C:x", "C:\\x", "\\\\host\\x", "a\\..\\..\\b"] {
            assert!(
                file_in(Path::new("base"), name, "json").is_err(),
                "{name:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_must_stay_inside_the_project() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::TempDir::new().unwrap();
        let project = tmp.path().join("a");
        let other = tmp.path().join("b");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(other.join(".forge")).unwrap();
        links_stay_inside(&project).unwrap(); // no .forge yet

        let forge = project.join(".forge");
        std::fs::create_dir_all(forge.join("knowledge/research")).unwrap();
        std::fs::create_dir_all(project.join("docs")).unwrap();
        symlink(project.join("docs"), forge.join("knowledge/docs")).unwrap();
        links_stay_inside(&project).unwrap(); // a link inside the project is fine

        for (target, link) in [
            (other.join(".forge"), "knowledge/research/deep"),
            (tmp.path().join("missing"), "events.jsonl"),
            (other.clone(), "results"),
        ] {
            symlink(target, forge.join(link)).unwrap();
            assert!(links_stay_inside(&project).is_err(), "{link}");
            std::fs::remove_file(forge.join(link)).unwrap();
        }
        links_stay_inside(&project).unwrap();

        // Behind an allowed link: the folder it points to holds a link that leads out.
        symlink(other.join(".forge"), project.join("docs/deep")).unwrap();
        assert!(links_stay_inside(&project).is_err());
        std::fs::remove_file(project.join("docs/deep")).unwrap();

        // Links that go round, and a link to a file that is not there yet, stay inside.
        symlink(&forge, forge.join("knowledge/round")).unwrap();
        std::fs::create_dir_all(forge.join("tasks")).unwrap();
        symlink("T-001.json", forge.join("tasks/T-001.md")).unwrap();
        // As in v1.8.5: a link to a folder that a later build makes, more than one level down.
        symlink("../build/reports/forge", forge.join("results")).unwrap();
        links_stay_inside(&project).unwrap();

        // Two links in a row, the second one out and to nothing. The second is not below
        // `.forge/`, so only following the first one finds it.
        let hop = project.join("hop");
        symlink(tmp.path().join("missing"), &hop).unwrap();
        symlink(&hop, forge.join("tasks/x")).unwrap();
        assert!(links_stay_inside(&project).is_err());
        std::fs::remove_file(&hop).unwrap();
        links_stay_inside(&project).unwrap();

        for out_and_missing in ["../../x/y", "../build/../../x", "../build/x/../../../y"] {
            symlink(out_and_missing, forge.join("later")).unwrap();
            assert!(links_stay_inside(&project).is_err(), "{out_and_missing}");
            std::fs::remove_file(forge.join("later")).unwrap();
        }

        let c = tmp.path().join("c");
        std::fs::create_dir_all(&c).unwrap();
        symlink(other.join(".forge"), c.join(".forge")).unwrap();
        assert!(links_stay_inside(&c).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_project_file_is_refused_only_when_a_link_takes_it_out() {
        use std::os::unix::fs::symlink;
        let root = tempfile::TempDir::new().unwrap();
        let project = root.path().join("p");
        std::fs::create_dir_all(project.join("docs")).unwrap();
        std::fs::write(root.path().join("other.md"), "other").unwrap();
        std::fs::write(project.join("AGENTS.md"), "own").unwrap();

        // Not there yet, a plain file, and links that stay in the project.
        symlink("AGENTS.md", project.join("CLAUDE.md")).unwrap();
        symlink("docs/later.md", project.join("later.md")).unwrap();
        for name in ["SPEC.md", "AGENTS.md", "CLAUDE.md", "later.md", "docs/a.md"] {
            assert_eq!(project_file(&project, name).unwrap(), project.join(name));
        }

        // A file outside, a file outside that does not exist, and a folder outside.
        symlink("../other.md", project.join("SPEC.md")).unwrap();
        symlink("../none.md", project.join("none.md")).unwrap();
        symlink("..", project.join("up")).unwrap();
        for name in ["SPEC.md", "none.md", "up/other.md", "up/new.md"] {
            let error = project_file(&project, name).unwrap_err().to_string();
            assert!(
                error.contains("leads out of this project"),
                "{name}: {error}"
            );
        }
    }
}
