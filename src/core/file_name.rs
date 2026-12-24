use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// The path `<dir>/<name>.<ext>`, or an error when `name` is not a plain name.
///
/// Every task, finding and knowledge id goes through here before it becomes part of a path, whether
/// it came from a caller or from a file on disk.
pub fn file_in(dir: &Path, name: &str, ext: &str) -> anyhow::Result<PathBuf> {
    Ok(dir.join(format!("{}.{ext}", plain(name)?)))
}

/// `name` itself when it is plain: letters, digits, `-`, `_` and `.`, and it does not start with
/// `.` or `-`. All ids forge writes have this form (`T-001`, `K-2026…-1a2b3c4d`).
pub fn plain(name: &str) -> anyhow::Result<&str> {
    let ok = !name.is_empty()
        && !name.starts_with(['.', '-'])
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !ok {
        anyhow::bail!("invalid name {name:?}: use letters, digits, '-', '_' and '.' only");
    }
    Ok(name)
}

/// `name` itself when it names one folder: a knowledge category. Looser than [`plain`], because a
/// folder made by hand may be called "release notes" or ".team-notes".
pub fn folder(name: &str) -> anyhow::Result<&str> {
    let bad = |c: char| matches!(c, '/' | '\\' | ':') || c.is_control();
    // Only dots and spaces: `.` and `..`, also as Windows reads them (`.. `).
    if name.trim_matches(['.', ' ']).is_empty() || name.chars().any(bad) {
        anyhow::bail!("invalid category {name:?}: use the name of one folder");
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
                "{} is a link that leads out of this project, or nowhere. Replace it with a real file or \
                 folder, or use --project with the project it belongs to.",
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

/// Where `path` leads, if that is inside `root`. A link to a file that does not exist counts by the
/// folder the file would be in.
fn target_inside(root: &Path, path: &Path) -> Option<PathBuf> {
    let target = path.canonicalize().ok().or_else(|| {
        let link = path.parent()?.join(std::fs::read_link(path).ok()?);
        let missing = link.parent()?.canonicalize().ok()?.join(link.file_name()?);
        std::fs::symlink_metadata(&missing)
            .is_err()
            .then_some(missing)
    })?;
    target.starts_with(root).then_some(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_names_are_kept() {
        for name in [
            "T-001",
            "V-12",
            "F-003",
            "U-1000",
            "K-20260101120000-1a2b3c4d",
            "research",
            "uncategorized",
            "my_task",
            "v1.2",
            "tâche-7",
        ] {
            let path = file_in(Path::new("base"), name, "json").unwrap();
            assert_eq!(path, Path::new("base").join(format!("{name}.json")));
        }
    }

    #[test]
    fn other_names_are_refused() {
        for name in [
            "", ".", "..", ".hidden", "-rf", "../T-001", "a/b", "/abs", "a\\b", "C:x", "a\0b",
            "a\nb", "a b", "a;b", "$(a)", "a`b`",
        ] {
            assert!(
                file_in(Path::new("base"), name, "json").is_err(),
                "{name:?}"
            );
        }
    }

    #[test]
    fn a_category_is_one_folder() {
        for name in [
            "research",
            "uncategorized",
            "release notes",
            "my_notes.v2",
            ".team-notes",
        ] {
            assert_eq!(folder(name).unwrap(), name);
        }
        for name in [
            "", " ", ".", "..", "...", ".. ", "../x", "a/b", "/abs", "a\\b", "C:x", "a\0b",
        ] {
            assert!(folder(name).is_err(), "{name:?}");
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
        links_stay_inside(&project).unwrap();

        // Two links in a row, the second one out and to nothing. The second is not below
        // `.forge/`, so only following the first one finds it.
        let hop = project.join("hop");
        symlink(tmp.path().join("missing"), &hop).unwrap();
        symlink(&hop, forge.join("tasks/x")).unwrap();
        assert!(links_stay_inside(&project).is_err());
        std::fs::remove_file(&hop).unwrap();
        links_stay_inside(&project).unwrap();

        let c = tmp.path().join("c");
        std::fs::create_dir_all(&c).unwrap();
        symlink(other.join(".forge"), c.join(".forge")).unwrap();
        assert!(links_stay_inside(&c).is_err());
    }
}
