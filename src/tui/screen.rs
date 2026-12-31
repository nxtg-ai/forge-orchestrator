//! What an agent shows in its terminal: whether it still works, and whether it gave up. The words are those
//! of Claude Code and of agy 1.6.7.

use crate::adapters::ending::GAVE_UP;

/// What the agents show while they work.
const AT_WORK: [&str; 2] = ["esc to interrupt", "esc to cancel"];

/// The last ten rows with something on them, where the prompt is. A program that has written little so far
/// is at the top of a high pane.
pub fn bottom(rows: &[String]) -> &[String] {
    let end = rows.iter().rposition(|row| !row.trim().is_empty());
    let end = end.map_or(0, |row| row + 1);
    &rows[end.saturating_sub(10)..end]
}

/// The agent works on, also when its prompt is there.
pub fn at_work(rows: &[String]) -> bool {
    rows.iter()
        .any(|row| AT_WORK.into_iter().any(|text| row.contains(text)))
        || in_background(rows)
}

/// The agent has its prompt back while a command of it runs in the background, and goes on by itself when
/// that command ends. agy lists the command above its status line, and counts it there when there is room;
/// Claude Code counts it in the line below its prompt.
pub fn in_background(rows: &[String]) -> bool {
    rows.iter().any(|row| {
        let row = row.trim();
        (row.starts_with("● [") && row.ends_with(" running"))
            || row.ends_with("task(s) · /tasks")
            || (row.starts_with("⏵⏵ ") && row.contains(" shell"))
    })
}

/// agy shows a list instead of its prompt, such as `/tasks`. Only Esc closes it.
pub fn list_is_open(rows: &[String]) -> bool {
    rows.iter()
        .any(|row| row.trim().starts_with("Keyboard: ↑/↓ navigate"))
}

/// Why the agent gave up on the last prompt. It is back at its prompt then, as after work that is done.
pub fn gave_up(rows: &[String]) -> Option<String> {
    let asked = |row: &String| {
        let text = row.strip_prefix('>').or_else(|| row.strip_prefix('❯'));
        text.is_some_and(|text| !text.trim().is_empty())
    };
    let begin = rows.iter().rposition(asked).map_or(0, |row| row + 1);
    let rows = &rows[begin..];
    // Claude Code: `∷ API Error: 400 …`, unless it went on after that. The rows of an answer are indented.
    let mark = |c: char| !c.is_alphanumeric();
    let its_error = |row: &&String| {
        !row.starts_with(' ') && row.trim_start_matches(mark).starts_with("API Error:")
    };
    let mut last_first = rows.iter().rev().take_while(|row| !row.starts_with('●'));
    if let Some(row) = last_first.find(its_error) {
        return Some(row.trim_start_matches(mark).trim().to_string());
    }
    let first = rows.iter().position(|row| row.contains(GAVE_UP))?;
    let text = rows[first..]
        .iter()
        .map(|row| row.trim())
        .take_while(|row| !row.is_empty() && !row.starts_with("Error ID:"))
        .collect::<Vec<_>>()
        .join(" ");
    crate::adapters::ending::why_gave_up(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(text: &str) -> Vec<String> {
        text.lines().map(str::to_string).collect()
    }

    const IDLE: &str = "> Write hello.md\n● Edited 1 file (hello.md)\n  done\n────\n>\n────\n? for shortcuts      Gemini 4 Neon · high";
    const ERROR: &str = "⚠ agent executor error: generating and executing: Error 400, Message: API key not valid. Please\npass a valid API key., Status: INVALID_ARGUMENT, Details: []\nError ID: 80900580-6654-4def-be04-12f45e72618b-1\n────\n>\n────\n? for shortcuts      Gemini 4 Neon · high";

    #[test]
    fn the_prompt_is_found_in_a_high_pane_too() {
        let idle = rows(IDLE);
        let high = [idle.clone(), vec![String::new(); 30]].concat();
        assert_eq!(bottom(&high), &idle[..]);
        let long = [
            vec!["? for shortcuts, says the answer".to_string()],
            idle.clone(),
            idle,
        ]
        .concat();
        assert_eq!(bottom(&long), &long[long.len() - 10..]);
        assert!(bottom(&[]).is_empty() && bottom(&[String::new()]).is_empty());
    }

    #[test]
    fn a_command_in_the_background_is_work() {
        assert!(!at_work(&rows(IDLE)));
        for (screen, background) in [
            (
                "⣟ Generating...\n>\nesc to cancel     Gemini 4 Neon · high",
                false,
            ),
            ("✻ Thinking… (12s · esc to interrupt)\n>", false),
            // The widths of a pane: 58, and 38, where the status line has no room for it.
            (
                "  done\n>\n  ● [12:20:20] sleep 20; echo ok running\n? for shortcuts  Gemini 4 Neon · high · 1 task(s) · /tasks",
                true,
            ),
            (
                ">\n  ● [12:20:45] sleep 20; ec... running\n? for shortcuts   Gemini 4 Neon · high",
                true,
            ),
            (
                ">\n? for shortcuts  Gemini 4 Neon · high · 3 task(s) · /tasks",
                true,
            ),
            // Claude Code 2.1.358.
            (
                "❯\n  ⏵⏵ bypass permissions on · 1 shell · ↓ to manage",
                true,
            ),
            (
                "❯\n  ⏵⏵ bypass permissions on · 2 shells · enter to view tasks",
                true,
            ),
        ] {
            assert!(at_work(&rows(screen)), "{screen}");
            assert_eq!(in_background(&rows(screen)), background, "{screen}");
        }
        let claude = "● done\n❯\n  ⏵⏵ bypass permissions on (shift+tab to cycle)";
        assert!(!at_work(&rows(claude)));
        // The answer of the agent speaks of such things.
        let answer = IDLE.replace("  done", "  ● the server is running");
        assert!(!at_work(&rows(&answer)));
    }

    #[test]
    fn a_list_is_no_prompt() {
        for keys in [
            "Keyboard: ↑/↓ navigate  ←/→ page  enter view output  k kill task",
            "Keyboard: ↑/↓ navigate  ←/→ page  ent",
        ] {
            let tasks = format!(">\n────\nTasks\n> ● [13:29:04] sleep 900   cancelled\n{keys}\n");
            assert!(list_is_open(&rows(&tasks)));
        }
        assert!(!list_is_open(&rows(IDLE)));
    }

    #[test]
    fn an_error_counts_for_the_last_prompt_only() {
        let failed = format!("> Write hello.md\n{ERROR}");
        let why = gave_up(&rows(&failed)).unwrap();
        assert_eq!(
            why,
            "Error 400, Message: API key not valid. Please pass a valid API key."
        );
        assert_eq!(gave_up(&rows(IDLE)), None);
        // The next task in the same program went well, or its prompt has left the screen.
        let before = failed.split("\n────").next().unwrap();
        assert_eq!(gave_up(&rows(&format!("{before}\n{IDLE}"))), None);
        assert!(gave_up(&rows(ERROR)).is_some());

        // Claude Code 2.1.358, which had written the file by then.
        let claude =
            "❯ Write hello.md\n● Write(hello.md)\n  ⎿ Wrote 1 line\n∷ API Error: 400 no such model";
        let idle = "────\n❯\u{a0}\n────\n  ⏵⏵ bypass permissions on (shift+tab to cycle)";
        let shows = |text: &str| gave_up(&rows(&format!("{claude}\n{text}\n{idle}")));
        assert_eq!(shows(""), Some("API Error: 400 no such model".into()));
        assert_eq!(shows("● done"), None, "it went on");
        assert_eq!(shows("❯ Again"), None, "the next prompt");
        for answer in [
            "API Error: 400, and that is fixed.",
            "it is an API Error: 400",
        ] {
            let answer = format!("❯ Look\n● The log says\n  {answer}\n{idle}");
            assert_eq!(gave_up(&rows(&answer)), None);
        }
    }
}
