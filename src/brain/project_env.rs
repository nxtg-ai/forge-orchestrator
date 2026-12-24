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
    let (_, key) = entries(project_root).find(|(name, _)| name == KEY)?;
    let file = project_root.join(".env");
    eprintln!("forge: using {KEY} from {}", file.display());
    Some(key)
}

/// Tells the user which variables in the project's `.env` forge does not use. Names only, and on
/// stderr: stdout may carry JSON.
pub fn name_ignored(project_root: &Path) {
    const SHOWN: usize = 5;
    let mut names: Vec<String> = Vec::new();
    for (name, _) in entries(project_root) {
        let name = printable(&name);
        if name != KEY && !names.contains(&name) {
            names.push(name);
        }
    }
    if names.is_empty() {
        return;
    }
    let more = match names.len().saturating_sub(SHOWN) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    names.truncate(SHOWN);
    eprintln!(
        "forge: ignored {}{more} in {}. Forge reads only {KEY} from a project's .env; put other \
         settings in ~/.forge/.env or your shell.",
        names.join(", "),
        project_root.join(".env").display()
    );
}

/// The entries up to the first line that cannot be read.
///
/// The parser puts the user's own settings in place of `$NAME`. A project must not get at those, so
/// every `$` goes before it reads the text: escaping would leave ways around it, and a key holds none.
fn entries(project_root: &Path) -> impl Iterator<Item = (String, String)> {
    let text = read(&project_root.join(".env")).unwrap_or_default();
    let text = String::from_utf8_lossy(&text).replace('$', "");
    dotenvy::from_read_iter(std::io::Cursor::new(text)).map_while(Result::ok)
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

/// `name` as it is safe to show: it comes from the project.
fn printable(name: &str) -> String {
    const LONGEST: usize = 40;
    let mut shown: String = name
        .chars()
        .take(LONGEST)
        .map(|c| match c {
            c if c.is_ascii_alphanumeric() || c == '_' => c,
            _ => '?',
        })
        .collect();
    if name.chars().nth(LONGEST).is_some() {
        shown.push_str("...");
    }
    shown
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
            std::fs::write(project.path().join(".env"), format!("A=b\n{line}\n")).unwrap();
            let (name, value) = entries(project.path()).nth(1).unwrap();
            assert_eq!((name.as_str(), value.as_str()), (KEY, "sk-proj-a_B-1"));
        }
    }

    #[test]
    fn a_name_is_shown_short_and_plain() {
        assert_eq!(printable("DATABASE_URL"), "DATABASE_URL");
        assert_eq!(printable("a\u{1b}[31m.b"), "a??31m?b");
        assert_eq!(printable(&"X".repeat(41)), format!("{}...", "X".repeat(40)));
    }
}
