//! Files are written beside the old one and then take its place, so that a reader or a stop in between
//! never meets half a file.

use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

/// Write `content` to `path`. A symlink at `path` is replaced instead of followed. The permissions of a
/// file that is there stay.
pub(crate) fn write_atomic(path: &Path, content: &[u8]) -> anyhow::Result<()> {
    let new = beside(path, content)?;
    Ok(or_remove(&new, std::fs::rename(&new, path))?)
}

/// Write `content` to `path` when it still holds `before`, looked at just before the new file takes its
/// place. `None`: there was no file.
pub(crate) fn write_unless_changed(
    path: &Path,
    content: &[u8],
    before: Option<&[u8]>,
) -> anyhow::Result<()> {
    let new = beside(path, content)?;
    let done = match before {
        None => take_free(&new, path),
        Some(before) => match std::fs::read(path) {
            Ok(now) if now == before => std::fs::rename(&new, path),
            Ok(_) => Err(ErrorKind::AlreadyExists.into()),
            Err(e) => Err(e),
        },
    };
    or_remove(&new, done).map_err(|e| match e.kind() {
        ErrorKind::AlreadyExists => anyhow::anyhow!(
            "{} changed while forge was about to write it, so it stays as it is. Run the command again.",
            path.display()
        ),
        _ => e.into(),
    })
}

/// Keeps `content`, which `path` holds, beside it under a name that is free. Returns the new path.
pub(crate) fn keep_copy(path: &Path, content: &[u8]) -> anyhow::Result<PathBuf> {
    let new = beside(path, content)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    for n in 1..1000 {
        let copy = path.with_file_name(match n {
            1 => format!("{name}{COPY}"),
            _ => format!("{name}{COPY}-{n}"),
        });
        match take_free(&new, &copy) {
            Ok(()) => return Ok(copy),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => or_remove(&new, Err(e))?,
        }
    }
    std::fs::remove_file(&new).ok();
    anyhow::bail!("there are 999 copies of {name} already")
}

/// Shows whether somebody changed forge's part. Git can change the line ends, and that is no change.
pub(crate) fn checksum(text: &str) -> String {
    // FNV-1a: against a mistake, not against somebody who wants to deceive.
    let text = text.replace("\r\n", "\n");
    let sum = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |sum, b| {
        (sum ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{sum:016x}")
}

/// The end of the name of a copy.
const COPY: &str = ".before-forge";

/// The end of the name of a new file until it takes its place. One stays behind when forge is stopped.
const UNFINISHED: &str = ".forge-tmp";

/// `git add` for everything but these two: what a person keeps out of git by its name must not come in
/// under another one.
pub(crate) const GIT_ADD_ALL: [&str; 6] = [
    "add",
    "-A",
    "--",
    ":/",
    ":(top,exclude,glob)**/*.before-forge*",
    ":(top,exclude,glob)**/.*.forge-tmp",
];

/// A whole new file in the folder of `path`, which only its owner can read until it has the permissions
/// of the file at `path`. Without one it has the usual permissions.
fn beside(path: &Path, content: &[u8]) -> io::Result<PathBuf> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("task");
    let new = dir.join(format!(".{name}.{}{UNFINISHED}", uuid::Uuid::new_v4()));
    let like = std::fs::symlink_metadata(path)
        .ok()
        .filter(|file| file.is_file());
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if like.is_some() {
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    }
    let mut file: File = options.open(&new)?;
    let written = (|| {
        file.write_all(content)?;
        if let Some(like) = like {
            file.set_permissions(like.permissions())?;
        }
        file.sync_all()
    })();
    drop(file);
    or_remove(&new, written)?;
    Ok(new)
}

/// Gives the file `new` the name `path`, unless something has it.
fn take_free(new: &Path, path: &Path) -> io::Result<()> {
    match std::fs::hard_link(new, path) {
        Ok(()) => {
            std::fs::remove_file(new).ok();
            Ok(())
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Err(e),
        // A file system without hard links.
        Err(_) if std::fs::symlink_metadata(path).is_ok() => Err(ErrorKind::AlreadyExists.into()),
        Err(_) => std::fs::rename(new, path),
    }
}

fn or_remove<T>(new: &Path, result: io::Result<T>) -> io::Result<T> {
    if result.is_err() {
        std::fs::remove_file(new).ok();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        let entries = std::fs::read_dir(dir).unwrap();
        let mut names: Vec<String> = entries
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn what_changed_in_between_stays() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("a.md");
        write_unless_changed(&file, b"one", None).unwrap();
        for before in [None, Some(&b"other"[..])] {
            let e = write_unless_changed(&file, b"two", before).unwrap_err();
            assert!(e.to_string().contains("stays as it is"), "{e}");
            assert_eq!(std::fs::read(&file).unwrap(), b"one");
        }
        write_unless_changed(&file, b"two", Some(b"one")).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"two");
        assert_eq!(names(dir.path()), ["a.md"], "nothing is left over");
    }

    #[test]
    fn copies_never_take_the_place_of_another() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("a.md");
        std::fs::write(&file, "x").unwrap();
        for text in ["one", "two"] {
            keep_copy(&file, text.as_bytes()).unwrap();
        }
        let all = ["a.md", "a.md.before-forge", "a.md.before-forge-2"];
        assert_eq!(names(dir.path()), all);
        assert_eq!(std::fs::read(dir.path().join(all[1])).unwrap(), b"one");
        assert_eq!(std::fs::read(dir.path().join(all[2])).unwrap(), b"two");
    }

    #[cfg(unix)]
    #[test]
    fn the_permissions_of_the_file_stay() {
        use std::os::unix::fs::PermissionsExt;
        for mode in [0o600, 0o664] {
            let dir = tempfile::TempDir::new().unwrap();
            let file = dir.path().join("a.md");
            std::fs::write(&file, "x").unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
            // A Windows drive below WSL can keep no such permissions.
            let before = std::fs::metadata(&file).unwrap().permissions().mode();
            let copy = keep_copy(&file, b"x").unwrap();
            write_atomic(&file, b"y").unwrap();
            for path in [file, copy] {
                let now = std::fs::metadata(path).unwrap().permissions().mode();
                assert_eq!(now, before);
            }
        }
    }
}
