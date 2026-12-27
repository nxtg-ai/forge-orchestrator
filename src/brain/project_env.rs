//! What forge reads from a project's `.env`: the OpenAI key for its own requests, nothing else.
//!
//! The project may come from someone else. Its `.env` is therefore never loaded into forge's
//! environment, which git, the agent CLIs and the quality gates inherit. Forge does not look for the
//! file in a folder above the project. It may be a link; then forge names the real file.

use crate::core::file_name::shared_from;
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
    match shared_from(&file) {
        Some(real) => format!("{} (a link to {})", file.display(), real.display()),
        None => file.display().to_string(),
    }
}

/// The entries of the project's `.env`. A line that is none is left out.
///
/// The parser puts the user's own settings in place of `$NAME`. A project must not get at those, so
/// every `$` goes before it reads the text: escaping would leave ways around it, and a key holds none.
fn entries(project_root: &Path) -> impl Iterator<Item = (String, String)> {
    let (text, whole) = read(&project_root.join(".env")).unwrap_or_default();
    let text = String::from_utf8_lossy(&text).replace('$', "");
    // Windows editors may put a byte-order mark first. The parser needs a line break at the very end.
    let text = format!("{}\n", text.trim_start_matches('\u{feff}'));
    let mut entries = Vec::new();
    for entry in dotenvy::from_read_iter(text.as_bytes()) {
        match entry {
            Ok(entry) => entries.push(entry),
            // Only a quote that is never closed gives back text up to the last line break. It must not
            // hide what is below it, so from there on every line counts by itself. Not in a file that
            // was cut: there the quote may close further on, and the lines are inside the value.
            Err(dotenvy::Error::LineParse(rest, _)) if whole && rest.ends_with('\n') => {
                entries.extend(
                    rest.split_inclusive('\n')
                        .filter_map(|line| dotenvy::from_read_iter(line.as_bytes()).next()?.ok()),
                );
            }
            Err(_) => {}
        }
    }
    entries.into_iter()
}

/// The start of `file`, in whole lines, and whether that is all of it. Only of a real file: reading a
/// pipe would never end.
fn read(file: &Path) -> Option<(Vec<u8>, bool)> {
    use std::io::Read;
    const MOST: usize = 64 * 1024;
    let mut text = Vec::new();
    let mut whole = true;
    if file.is_file() {
        let file = std::fs::File::open(file).ok()?;
        file.take(MOST as u64 + 1).read_to_end(&mut text).ok()?;
        whole = text.len() <= MOST;
        if !whole {
            let end = text.iter().rposition(|b| *b == b'\n').unwrap_or(0);
            text.truncate(end);
        }
    }
    Some((text, whole))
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
            for text in [
                format!("\u{feff}{line}\n"),
                format!("A=My App\n{line}\n"),
                format!("A=it's\n{line}\n"),
            ] {
                std::fs::write(project.path().join(".env"), &text).unwrap();
                let found = entries(project.path()).find(|(name, _)| name == KEY);
                assert_eq!(found.unwrap().1, "sk-proj-a_B-1", "{text}");
            }
        }
    }

    #[test]
    fn a_value_over_several_lines_stays_one_and_a_cut_line_is_no_entry() {
        let project = tempfile::TempDir::new().unwrap();
        let file = project.path().join(".env");
        let key = || {
            entries(project.path())
                .find(|(name, _)| name == KEY)
                .map(|(_, value)| value)
        };
        std::fs::write(
            &file,
            "NOTE=\"a\nOPENAI_API_KEY=old\n\"\nOPENAI_API_KEY=new\n",
        )
        .unwrap();
        assert_eq!(key().as_deref(), Some("new"));
        // Also beside a line that is no entry, and above a quote that is never closed.
        for (above, below) in [("A=My App\n", ""), ("", "A=\"open\nB=2\n")] {
            let note = "NOTE=\"a\nOPENAI_API_KEY=old\n\"\nOPENAI_API_KEY=new\n";
            std::fs::write(&file, format!("{above}{note}{below}")).unwrap();
            assert_eq!(key().as_deref(), Some("new"), "{above}{below}");
        }

        // The key goes over the end of what is read, and then lies behind it.
        for before in [64 * 1024 - 20, 64 * 1024] {
            let filler = "#".repeat(before - 1);
            std::fs::write(
                &file,
                format!("{filler}\nOPENAI_API_KEY=sk-proj-1234567890\n"),
            )
            .unwrap();
            assert_eq!(key(), None, "{before}");
        }
        // The last whole line counts, spaces at its end included.
        let line = "OPENAI_API_KEY=whole  \n";
        let filler = "#".repeat(64 * 1024 - line.len());
        std::fs::write(&file, format!("{filler}\n{line}more=1\n")).unwrap();
        assert_eq!(key().as_deref(), Some("whole"));
        // A value that goes over the end of what is read stays one value, so it is no entry.
        let filler = "x\n".repeat(32 * 1024);
        std::fs::write(&file, format!("NOTE=\"a\nOPENAI_API_KEY=old\n{filler}\"\n")).unwrap();
        assert_eq!(key(), None);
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
