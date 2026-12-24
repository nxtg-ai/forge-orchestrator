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

/// The entries up to the first line that cannot be read. Only a real file: reading a folder or a
/// pipe would never end.
fn entries(project_root: &Path) -> impl Iterator<Item = (String, String)> {
    let file = project_root.join(".env");
    let entries = file
        .is_file()
        .then(|| dotenvy::from_path_iter(&file).ok())
        .flatten();
    entries.into_iter().flatten().map_while(Result::ok)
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
    use super::printable;

    #[test]
    fn a_name_is_shown_short_and_plain() {
        assert_eq!(printable("DATABASE_URL"), "DATABASE_URL");
        assert_eq!(printable("a\u{1b}[31m.b"), "a??31m?b");
        assert_eq!(printable(&"X".repeat(41)), format!("{}...", "X".repeat(40)));
    }
}
