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

/// agy has its prompt back while a command of it runs in the background, and goes on by itself when that
/// command ends. It lists the command above its status line, and counts it there when there is room.
pub fn in_background(rows: &[String]) -> bool {
    rows.iter().any(|row| {
        let row = row.trim();
        (row.starts_with("● [") && row.ends_with(" running")) || row.ends_with("task(s) · /tasks")
    })
}

/// Why the agent gave up on the last prompt. It is back at its prompt then, as after work that is done.
pub fn gave_up(rows: &[String]) -> Option<String> {
    let asked = |row: &String| row.strip_prefix("> ").is_some_and(|t| !t.trim().is_empty());
    let begin = rows.iter().rposition(asked).map_or(0, |row| row + 1);
    let rows = &rows[begin..];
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
        ] {
            assert!(at_work(&rows(screen)), "{screen}");
            assert_eq!(in_background(&rows(screen)), background, "{screen}");
        }
        // The answer of the agent speaks of such things.
        let answer = IDLE.replace("  done", "  ● the server is running");
        assert!(!at_work(&rows(&answer)));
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
    }
}
