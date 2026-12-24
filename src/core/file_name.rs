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
/// folder made by hand may be called "release notes".
pub fn folder(name: &str) -> anyhow::Result<&str> {
    let bad = |c: char| matches!(c, '/' | '\\' | ':') || c.is_control();
    if name.trim().is_empty() || name.starts_with('.') || name.chars().any(bad) {
        anyhow::bail!("invalid category {name:?}: use the name of one folder");
    }
    Ok(name)
}

/// Refuses a project whose `.forge/` is, or holds, a link that leads out of the project.
///
/// Forge reads and writes many fixed and computed names below `.forge/`, and a link among them
/// (a cloned project can carry one) would take any of those somewhere else. No `.forge/` is fine.
pub fn links_stay_inside(project: &Path) -> anyhow::Result<()> {
    let forge_dir = project.join(".forge");
    if std::fs::symlink_metadata(&forge_dir).is_err() {
        return Ok(());
    }
    let root = project.canonicalize()?;
    check_link(&root, &forge_dir)?;
    let mut folders = vec![forge_dir];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue; // not a folder, or not readable: nothing below it can be followed
        };
        for entry in entries.flatten() {
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                check_link(&root, &entry.path())?;
            } else if kind.is_dir() {
                folders.push(entry.path());
            }
        }
    }
    Ok(())
}

fn check_link(root: &Path, path: &Path) -> anyhow::Result<()> {
    if !path.canonicalize().is_ok_and(|p| p.starts_with(root)) {
        anyhow::bail!(
            "{} is a link that leads out of this project (or nowhere). Replace it with a real file \
             or folder, or use --project with the project it belongs to.",
            path.display()
        );
    }
    Ok(())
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
        for name in ["research", "uncategorized", "release notes", "my_notes.v2"] {
            assert_eq!(folder(name).unwrap(), name);
        }
        for name in [
            "", " ", ".", "..", ".x", "../x", "a/b", "/abs", "a\\b", "C:x", "a\0b",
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

        let c = tmp.path().join("c");
        std::fs::create_dir_all(&c).unwrap();
        symlink(other.join(".forge"), c.join(".forge")).unwrap();
        assert!(links_stay_inside(&c).is_err());
    }
}
