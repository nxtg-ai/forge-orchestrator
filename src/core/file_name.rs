use std::collections::HashSet;
use std::io::{self, ErrorKind};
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
/// link points to is searched too. What cannot be read is refused, and so is a pipe or a device,
/// which a read may never come back from. No `.forge/` is fine.
///
/// `.forge/worktrees/` is not searched: forge opens nothing in there, and a checkout or a Python
/// environment in it holds links of its own. It is searched when another link below `.forge/` leads
/// to it or to a folder above it, because one of forge's own names then reaches it.
pub fn links_stay_inside(project: &Path) -> anyhow::Result<()> {
    let forge_dir = project.join(".forge");
    let worktrees = forge_dir.join("worktrees");
    let real_worktrees = worktrees.canonicalize().ok();
    let mut search_worktrees = false;
    let root = project.canonicalize().ok();
    let mut to_check = vec![forge_dir.clone()];
    let mut searched = HashSet::new();
    while let Some(path) = to_check.pop() {
        let cannot = |e| anyhow::anyhow!("cannot check {} for links: {e}", path.display());
        // Nothing here: no `.forge/`, or another process removed the entry a moment ago.
        if is_missing(&path).map_err(cannot)? {
            continue;
        }
        let target = match target_inside(project, root.as_deref(), &path) {
            Err(e) if e.kind() == ErrorKind::NotFound && is_missing(&path)? => continue,
            target => target.map_err(cannot)?,
        };
        let Some(target) = target else {
            anyhow::bail!(
                "{} is a link that leads out of this project, or nowhere. Replace it with a real \
                 file or folder, or use --project with the project it belongs to.",
                path.display()
            );
        };
        if !search_worktrees
            && path != forge_dir
            && path != worktrees
            && path.is_symlink()
            && real_worktrees
                .as_ref()
                .is_some_and(|w| w.starts_with(&target))
        {
            search_worktrees = true;
            to_check.push(worktrees.clone());
        }
        let search = search_worktrees || path != worktrees;
        let entries = match std::fs::metadata(&path) {
            Ok(found) if may_never_end(found.file_type()) => return Err(not_a_file(&path)),
            Ok(found) if found.is_dir() && search && searched.insert(target) => {
                std::fs::read_dir(&path)
            }
            Ok(_) => continue,
            Err(e) => Err(e),
        };
        let entries = match entries {
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            entries => entries.map_err(cannot)?,
        };
        for entry in entries {
            let entry = entry.map_err(cannot)?;
            let kind = entry.file_type().map_err(cannot)?;
            if kind.is_symlink() || kind.is_dir() || may_never_end(kind) {
                to_check.push(entry.path());
            }
        }
    }
    Ok(())
}

/// The path of `name`, a file forge reads or writes in the project itself (`SPEC.md`, `CLAUDE.md`),
/// or an error when a link takes it out of the project, or when it is a pipe or a device. The file
/// does not have to exist.
pub fn project_file(project: &Path, name: impl AsRef<Path>) -> anyhow::Result<PathBuf> {
    let path = project.join(name);
    let root = project.canonicalize().ok();
    let cannot = |e| anyhow::anyhow!("cannot check {} for links: {e}", path.display());
    let to_check = if is_missing(&path).map_err(cannot)? {
        path.parent().unwrap_or(project)
    } else {
        &path
    };
    if target_inside(project, root.as_deref(), to_check)
        .map_err(cannot)?
        .is_none()
    {
        anyhow::bail!(
            "{} leads out of this project, or nowhere, through a link. Replace the link with a real \
             file or folder.",
            path.display()
        );
    }
    if std::fs::metadata(&path).is_ok_and(|found| may_never_end(found.file_type())) {
        return Err(not_a_file(&path));
    }
    Ok(path)
}

/// Whether opening or reading this can wait without end: a named pipe or a device.
#[cfg(unix)]
fn may_never_end(kind: std::fs::FileType) -> bool {
    use std::os::unix::fs::FileTypeExt;
    kind.is_fifo() || kind.is_char_device() || kind.is_block_device()
}

#[cfg(not(unix))]
fn may_never_end(_: std::fs::FileType) -> bool {
    false
}

fn not_a_file(path: &Path) -> anyhow::Error {
    anyhow::anyhow!(
        "{} is a pipe or a device. Replace it with a real file.",
        path.display()
    )
}

/// The real file behind `path`, when a link takes it out of the folder it is in.
///
/// For files that a user may share between projects on purpose: forge reads them and says so.
pub fn shared_from(path: &Path) -> Option<PathBuf> {
    let real = path.canonicalize().ok()?;
    let folder = path.parent()?.canonicalize().ok()?;
    (!real.starts_with(folder)).then_some(real)
}

/// Whether there is nothing at `path`, not even a link. Any other failure is an error.
fn is_missing(path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(true),
        found => found.map(|_| false),
    }
}

/// Where `path` leads, if that is inside `root`. A link to something that does not exist yet
/// counts by the nearest folder above it that does.
///
/// `root` is `project` with every link resolved. Without it (some Windows volumes cannot resolve a
/// path) `path` is inside when no part of it below `project` is a link.
fn target_inside(project: &Path, root: Option<&Path>, path: &Path) -> io::Result<Option<PathBuf>> {
    let Some(root) = root else {
        let below = path.strip_prefix(project);
        if !below.is_ok_and(|p| p.components().all(|c| matches!(c, Component::Normal(_)))) {
            return Ok(None);
        }
        for part in path.ancestors().take_while(|part| *part != project) {
            if std::fs::symlink_metadata(part)?.is_symlink() {
                return Ok(None);
            }
        }
        return Ok(Some(path.to_path_buf()));
    };
    let target = match path.canonicalize() {
        Ok(target) => target,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let folder = path.parent().unwrap_or(root);
            let link = folder.join(std::fs::read_link(path)?);
            let mut above = link.as_path();
            while is_missing(above)? {
                match above.parent() {
                    Some(parent) => above = parent,
                    None => return Ok(None),
                }
            }
            // `link` itself is there, so it is a second link that leads nowhere.
            if above == link {
                return Ok(None);
            }
            // Below a folder that exists, a `..` could still climb out.
            let missing = link.strip_prefix(above).unwrap_or(&link);
            if !missing
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
            {
                return Ok(None);
            }
            above.canonicalize()?.join(missing)
        }
        Err(e) => return Err(e),
    };
    Ok(target.starts_with(root).then_some(target))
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

    #[cfg(unix)]
    #[test]
    fn what_forge_never_opens_and_what_cannot_be_read() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = tempfile::TempDir::new().unwrap();
        let project = root.path().join("p");
        let forge = project.join(".forge");
        std::fs::create_dir_all(forge.join("worktrees/t/venv")).unwrap();
        std::fs::create_dir_all(forge.join("tasks")).unwrap();

        // A checkout holds links of its own.
        symlink("/usr/bin/env", forge.join("worktrees/t/venv/python")).unwrap();
        links_stay_inside(&project).unwrap();
        // The folder itself is checked, and so is a link that leads into it.
        symlink("worktrees/t", forge.join("results")).unwrap();
        assert!(links_stay_inside(&project).is_err());
        std::fs::remove_file(forge.join("results")).unwrap();
        // A link to a folder above it makes it a part of `knowledge/`.
        for above in [".", ".."] {
            symlink(above, forge.join("knowledge")).unwrap();
            assert!(links_stay_inside(&project).is_err(), "{above}");
            std::fs::remove_file(forge.join("knowledge")).unwrap();
        }
        links_stay_inside(&project).unwrap();

        // Two links that lead to each other are an error, not "nothing there".
        symlink("b", forge.join("a")).unwrap();
        symlink("a", forge.join("b")).unwrap();
        let error = links_stay_inside(&project).unwrap_err().to_string();
        assert!(error.contains("cannot check"), "{error}");
        std::fs::remove_file(forge.join("a")).unwrap();
        std::fs::remove_file(forge.join("b")).unwrap();

        // A folder that cannot be listed. Root can list every folder, so the check needs another user.
        let closed = std::fs::Permissions::from_mode(0o000);
        std::fs::set_permissions(forge.join("tasks"), closed).unwrap();
        if std::fs::read_dir(forge.join("tasks")).is_err() {
            let error = links_stay_inside(&project).unwrap_err().to_string();
            assert!(error.contains("cannot check"), "{error}");
        }
        let open = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(forge.join("tasks"), open).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_project_file_behind_links_that_go_round_is_an_error() {
        use std::os::unix::fs::symlink;
        let root = tempfile::TempDir::new().unwrap();
        symlink("b.md", root.path().join("SPEC.md")).unwrap();
        symlink("SPEC.md", root.path().join("b.md")).unwrap();
        let error = project_file(root.path(), "SPEC.md")
            .unwrap_err()
            .to_string();
        assert!(error.contains("cannot check"), "{error}");
    }

    /// Reading a named pipe waits for a writer that never comes.
    #[cfg(unix)]
    #[test]
    fn a_pipe_is_refused_and_not_opened() {
        let root = tempfile::TempDir::new().unwrap();
        let project = root.path();
        std::fs::create_dir_all(project.join(".forge/tasks")).unwrap();
        for name in [".forge/state.json", ".forge/tasks/T-001.json", "SPEC.md"] {
            let pipe = project.join(name);
            let made = std::process::Command::new("mkfifo").arg(&pipe).status();
            assert!(made.unwrap().success(), "{name}");
            let error = if name == "SPEC.md" {
                project_file(project, name).unwrap_err()
            } else {
                links_stay_inside(project).unwrap_err()
            };
            assert!(error.to_string().contains("is a pipe"), "{name}: {error}");
            // The same behind a link that stays in the project.
            let link = project.join(".forge/link");
            std::fs::rename(&pipe, project.join("pipe")).unwrap();
            std::os::unix::fs::symlink("../pipe", &link).unwrap();
            let error = links_stay_inside(project).unwrap_err().to_string();
            assert!(error.contains("is a pipe"), "{name}: {error}");
            std::fs::remove_file(&link).unwrap();
            std::fs::remove_file(project.join("pipe")).unwrap();
            links_stay_inside(project).unwrap();
        }
    }

    /// Where the system cannot resolve a path, a real file or folder still passes and no link does.
    #[cfg(unix)]
    #[test]
    fn without_a_resolved_root_only_links_are_refused() {
        let root = tempfile::TempDir::new().unwrap();
        let project = root.path();
        std::fs::create_dir(project.join("dir")).unwrap();
        std::fs::write(project.join("dir/file"), "").unwrap();
        std::os::unix::fs::symlink("dir", project.join("link")).unwrap();
        let inside = |name| target_inside(project, None, &project.join(name)).unwrap();
        assert_eq!(inside("dir/file"), Some(project.join("dir/file")));
        assert_eq!(inside("link"), None);
        assert_eq!(inside("link/file"), None);
        assert_eq!(inside("dir/../../x"), None);
        assert_eq!(inside("/"), None);
    }
}
