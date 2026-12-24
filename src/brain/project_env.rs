//! What forge reads from a project's `.env`: the OpenAI key for its own requests, nothing else.
//!
//! The project may come from someone else. Its `.env` is therefore never loaded into forge's
//! environment, which git, the agent CLIs and the quality gates inherit. Only the file in the
//! project folder itself is read, none in a folder above it.

use std::path::Path;

/// The one variable forge reads from a project's `.env`, as the guide documents it.
const KEY: &str = "OPENAI_API_KEY";

/// The key for forge's own requests to OpenAI: the user's (from the shell or `~/.forge/.env`), or
/// else the one in the project's `.env`. Says so when it is the project's.
pub fn openai_key(project_root: &Path) -> Option<String> {
    if let Ok(key) = std::env::var(KEY) {
        return Some(key);
    }
    let (_, key) = entries(project_root).find(|(name, value)| name == KEY && !value.is_empty())?;
    eprintln!("forge: using {KEY} from {}", shown(project_root));
    Some(key)
}

/// Tells the user which variables in the project's `.env` forge does not use. Names only, and on
/// stderr: stdout may carry JSON.
pub fn name_ignored(project_root: &Path) {
    const SHOWN: usize = 5;
    let (mut names, mut others) = (Vec::new(), 0);
    for (name, value) in entries(project_root) {
        if name == KEY || names.contains(&name) {
            continue;
        }
        if names.len() < SHOWN && is_plainly_a_name(&name, &value) {
            names.push(name);
        } else {
            others += 1;
        }
    }
    let ignored = match (names.is_empty(), others) {
        (true, 0) => return,
        (true, n) => format!("{n} setting(s)"),
        (false, 0) => names.join(", "),
        (false, n) => format!("{} and {n} more", names.join(", ")),
    };
    eprintln!(
        "forge: ignored {ignored} in {}. Forge reads only {KEY} from a project's .env; set the \
         others in your shell.",
        shown(project_root)
    );
}

/// Whether `name` can be shown: it comes from the project, and it may not be a name at all. A line
/// of a wrapped secret (`c2VjcmV0MTIz==`) reads as a name with an empty value or with `=` as value.
fn is_plainly_a_name(name: &str, value: &str) -> bool {
    name.len() <= 40
        && name.starts_with(|c: char| c.is_ascii_uppercase())
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        && !value.is_empty()
        && !value.starts_with('=')
}

/// The project's `.env` as the user should see it. It may be a link to a file that several projects
/// share; then with the real file.
fn shown(project_root: &Path) -> String {
    let file = project_root.join(".env");
    let real = file.canonicalize().ok();
    let root = project_root.canonicalize().ok();
    match (real, root) {
        (Some(real), Some(root)) if !real.starts_with(&root) => {
            format!("{} (a link to {})", file.display(), real.display())
        }
        _ => file.display().to_string(),
    }
}

/// The entries of the project's `.env`. A line that is none is left out.
///
/// The parser puts the user's own settings in place of `$NAME`. A project must not get at those, so
/// every `$` goes before it reads the text: escaping would leave ways around it, and a key holds none.
fn entries(project_root: &Path) -> impl Iterator<Item = (String, String)> {
    let text = read(&project_root.join(".env")).unwrap_or_default();
    let text = String::from_utf8_lossy(&text).replace('$', "");
    // Windows editors may put a byte-order mark first.
    let text = text.trim_start_matches('\u{feff}').to_string();
    dotenvy::from_read_iter(std::io::Cursor::new(text)).filter_map(Result::ok)
}

/// The start of `file`. Only of a real file: reading a pipe would never end.
fn read(file: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    const MOST: u64 = 1024 * 1024;
    let mut text = Vec::new();
    if file.is_file() {
        let file = std::fs::File::open(file).ok()?;
        file.take(MOST).read_to_end(&mut text).ok()?;
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `PATH` stands for any setting of the user's. A key never holds a `$`, so it is dropped.
    #[test]
    fn a_value_never_takes_in_another_setting_of_the_users() {
        let project = tempfile::TempDir::new().unwrap();
        let path = std::env::var("PATH").unwrap();
        for value in [
            "$PATH",
            "${PATH}",
            "\"$PATH\"",
            "\\$PATH",
            "\\\\$PATH",
            "$$PATH",
            "a${PATH}b",
            "'$PATH'",
        ] {
            let line = format!("OPENAI_API_KEY={value}\n");
            std::fs::write(project.path().join(".env"), line).unwrap();
            for (_, value) in entries(project.path()) {
                assert!(!value.contains(&path), "{value}");
            }
        }
        for line in [
            "OPENAI_API_KEY=sk-proj-a_B-1",
            "export OPENAI_API_KEY='sk-proj-a_B-1' # mine",
            "OPENAI_API_KEY=\"sk-proj-a_B-1\"\r",
        ] {
            // First in a file with a byte-order mark, and below a line that is no entry.
            for text in [format!("\u{feff}{line}\n"), format!("A=My App\n{line}\n")] {
                std::fs::write(project.path().join(".env"), text).unwrap();
                let (name, value) = entries(project.path()).next().unwrap();
                assert_eq!((name.as_str(), value.as_str()), (KEY, "sk-proj-a_B-1"));
            }
        }
    }

    #[test]
    fn only_what_is_plainly_a_name_is_shown() {
        assert!(is_plainly_a_name("DATABASE_URL", "x"));
        for (name, value) in [
            ("SECRETPARTmarker12345", "="),
            ("MFRGGZDFMZTQ", "="),
            ("MFRGGZDFMZTQ", ""),
            ("c2VjcmV0", "x"),
            ("_A", "x"),
            ("A.B", "x"),
        ] {
            assert!(!is_plainly_a_name(name, value), "{name}={value}");
        }
        assert!(!is_plainly_a_name(&"X".repeat(41), "x"));
    }
}
