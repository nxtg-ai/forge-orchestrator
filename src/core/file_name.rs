use std::path::{Path, PathBuf};

/// The path `<dir>/<name>.<ext>`, or an error when `name` is not a plain name.
///
/// Every task, finding and knowledge id, and every knowledge category, goes through here before it
/// becomes part of a path, whether it came from a caller or from a file on disk.
pub fn file_in(dir: &Path, name: &str, ext: &str) -> anyhow::Result<PathBuf> {
    Ok(dir.join(format!("{}.{ext}", plain(name)?)))
}

/// `name` itself when it is plain: letters, digits, `-`, `_` and `.`, and it does not start with
/// `.` or `-`. All ids and categories forge writes have this form (`T-001`, `K-2026…-1a2b3c4d`).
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
}
