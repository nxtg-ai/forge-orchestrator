//! `CLAUDE.md`, `AGENTS.md` and `ANTIGRAVITY.md`: forge tells the tools about their tasks there, and
//! people write their own rules there. So forge changes only the part between its two marker lines, and
//! leaves a file without them alone.

use crate::core::file_name::project_file;
use crate::core::whole_file::{keep_copy, write_unless_changed};
use anyhow::Context;
use std::path::{Path, PathBuf};

const BEGIN: &str = "<!-- forge:begin ";
const END: &str = "<!-- forge:end -->";
/// The last line of what forge wrote before it had markers, in every version and for every tool.
const OLD_END: &str = "- Check `.forge/state.json` for current orchestration state";
/// Some editors put it before the first line.
const BOM: char = '\u{feff}';

/// What became of one file.
#[derive(Debug, PartialEq, Eq)]
pub struct Written {
    /// The file is somebody else's and stays as it is. Forge's text is in `.forge/context/`.
    pub apart: bool,
    /// A file as it was before, kept because forge could not know whether its part held words of
    /// somebody else. Below the project's folder.
    pub copy: Option<String>,
    /// The file takes in the text of `.forge/context/` already.
    pub included: bool,
}

/// Puts `text` into the project's file `name`, or into `.forge/context/` when the file is not forge's.
pub fn write(project_root: &Path, name: &str, text: &str) -> anyhow::Result<Written> {
    let forge_dir = project_root.join(".forge");
    let _exclusive = crate::core::reserve::exclusive(&forge_dir)?;
    let path = project_file(project_root, name)?;
    let context = forge_dir.join("context");
    let below = |copy: PathBuf| {
        let root = project_root.canonicalize().unwrap_or_default();
        let copy = copy.strip_prefix(root).unwrap_or(&copy);
        copy.display().to_string()
    };

    if let Put::Done { copy } = put(&path, name, text)? {
        remove_unused(&context.join(name), &path, name);
        return Ok(Written {
            apart: false,
            copy: copy.map(below),
            included: false,
        });
    }
    let theirs = std::fs::read(&path).unwrap_or_default();
    let line = match name {
        "CLAUDE.md" => "@.forge/context/CLAUDE.md".to_string(),
        _ => format!(".forge/context/{name}"),
    };
    std::fs::create_dir_all(&context)?;
    let apart = project_file(project_root, Path::new(".forge/context").join(name))?;
    let copy = match put(&apart, name, text)? {
        Put::Done { copy } => copy,
        // This folder is forge's, but somebody may have written into the file.
        Put::Theirs => {
            let old = std::fs::read(&apart)?;
            let copy = keep_copy(&apart.canonicalize()?, &old)?;
            write_unless_changed(&apart, block(name, text, "\n").as_bytes(), Some(&old))?;
            Some(copy)
        }
    };
    Ok(Written {
        apart: true,
        copy: copy.map(below),
        included: String::from_utf8_lossy(&theirs).contains(&line),
    })
}

enum Put {
    Done { copy: Option<PathBuf> },
    Theirs,
}

fn put(path: &Path, name: &str, text: &str) -> anyhow::Result<Put> {
    if !path.exists() {
        let new = block(name, text, "\n");
        // A link to a file that is not there yet: the file comes, and the link stays.
        if path.is_symlink() {
            std::fs::write(path, new)
                .with_context(|| format!("cannot write {}", path.display()))?;
        } else {
            write_unless_changed(path, new.as_bytes(), None)?;
        }
        return Ok(Put::Done { copy: None });
    }
    // Behind a link the file itself is replaced and not the link.
    let path = path.canonicalize()?;
    let old = std::fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
    // Who closes a file for writing wants to keep it.
    let closed = std::fs::metadata(&path)?.permissions().readonly();
    let new = std::str::from_utf8(&old)
        .ok()
        .filter(|_| !closed)
        .and_then(|old| renew(old, name, text));
    let Some((new, changed)) = new else {
        return Ok(Put::Theirs);
    };
    let copy = match changed {
        true => Some(keep_copy(&path, &old)?),
        false => None,
    };
    write_unless_changed(&path, new.as_bytes(), Some(&old))?;
    Ok(Put::Done { copy })
}

/// Removes the text in `.forge/context/` when nothing needs it any more and all of it is forge's.
fn remove_unused(apart: &Path, used: &Path, name: &str) {
    let ours = std::fs::read_to_string(apart).is_ok_and(|text| {
        marked(&text, name).is_some_and(|part| {
            part.before.is_empty() && part.after.is_empty() && part.sum == checksum(part.inner)
        })
    });
    let same = apart.canonicalize().ok() == used.canonicalize().ok();
    if ours && !same {
        std::fs::remove_file(apart).ok();
    }
}

/// The new content of a file that holds a part of forge, and whether that part may hold words of
/// somebody else. `None`: the file is not forge's, or forge cannot tell where its part ends.
fn renew(old: &str, name: &str, text: &str) -> Option<(String, bool)> {
    let line_end = if old.contains("\r\n") { "\r\n" } else { "\n" };
    let block = block(name, text, line_end);
    if let Some(part) = marked(old, name) {
        let new = format!("{}{block}{}", part.before, part.after);
        return Some((new, part.sum != checksum(part.inner)));
    }
    // Of a forge without markers: its first line, and its last one once. What stands below stays.
    let bare = old.trim_start_matches(BOM);
    let heading = format!("# {name} (Auto-generated by Forge Orchestrator)");
    if old.contains(BEGIN) || bare.lines().next() != Some(&heading) {
        return None;
    }
    let mut ends = lines(old).filter(|(_, line)| *line == OLD_END);
    let (end, _) = ends.next()?;
    if ends.next().is_some() {
        return None;
    }
    let bom = &old[..old.len() - bare.len()];
    let after = after_line(old, end);
    Some((format!("{bom}{block}{after}"), true))
}

/// The text of such a file without the part of forge: what somebody else wrote.
pub fn without_forge(name: &str, text: &str) -> String {
    // The new part is empty here, so what is left around it is the rest.
    let empty = block(name, "", if text.contains("\r\n") { "\r\n" } else { "\n" });
    match renew(text, name, "") {
        Some((rest, _)) => rest.replacen(&empty, "", 1),
        None => text.to_string(),
    }
}

/// A text with one part of forge.
struct Part<'a> {
    before: &'a str,
    sum: &'a str,
    inner: &'a str,
    after: &'a str,
}

fn marked<'a>(text: &'a str, name: &str) -> Option<Part<'a>> {
    let begin = format!("{BEGIN}{name} ");
    let mut begins = lines(text).filter(|(_, line)| line.starts_with(&begin));
    let (start, line) = begins.next()?;
    if begins.next().is_some() {
        return None;
    }
    let sum = line[begin.len()..].split(' ').next()?;
    let rest = after_line(text, start);
    let first = text.len() - rest.len();
    let ends: Vec<usize> = lines(rest)
        .filter(|(_, line)| *line == END)
        .map(|(at, _)| first + at)
        .collect();
    let part = |end: usize| Part {
        before: &text[..start],
        sum,
        inner: &text[first..end],
        after: after_line(text, end),
    };
    // Somebody may have written the last marker into a rule of their own. The checksum tells which of
    // them is forge's; without it only a single one is certain.
    let known = ends
        .iter()
        .copied()
        .map(part)
        .find(|p| p.sum == checksum(p.inner));
    known.or_else(|| match ends[..] {
        [end] => Some(part(end)),
        _ => None,
    })
}

/// The lines of a text without their ends, and where each begins. A mark at the start of the file is no
/// part of its first line.
fn lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut next = 0;
    text.split_inclusive('\n').map(move |line| {
        let bare = line.trim_start_matches(BOM);
        let at = next + (line.len() - bare.len());
        next += line.len();
        (at, bare.trim_end_matches(['\r', '\n']))
    })
}

/// What follows the line that begins at `at`.
fn after_line(text: &str, at: usize) -> &str {
    text[at..].split_once('\n').map_or("", |(_, after)| after)
}

fn block(name: &str, text: &str, line_end: &str) -> String {
    // A task can hold any text, also a marker.
    let text = text.replace("<!-- forge:", "<!-- forge :");
    let text = format!("{}\n", text.trim_end().replace("\r\n", "\n"));
    let sum = checksum(&text);
    format!(
        "{BEGIN}{name} {sum} Forge writes from here to forge:end again and again. Your own text is safe \
         above and below. -->\n{text}{END}\n"
    )
    .replace('\n', line_end)
}

/// Shows whether somebody changed forge's part. Git can change the line ends, and that is no change.
fn checksum(text: &str) -> String {
    // FNV-1a: against a mistake, not against somebody who wants to deceive.
    let text = text.replace("\r\n", "\n");
    let sum = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |sum, b| {
        (sum ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{sum:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAME: &str = "CLAUDE.md";

    fn text(tasks: &str) -> String {
        format!(
            "# {NAME} (Auto-generated by Forge Orchestrator)\n\n## Assigned Tasks\n\n{tasks}\n\n\
             ## Governance\n\n{OLD_END}\n\n"
        )
    }

    fn part(tasks: &str) -> String {
        block(NAME, &text(tasks), "\n")
    }

    fn renewed(old: &str) -> Option<(String, bool)> {
        renew(old, NAME, &text("new"))
    }

    #[test]
    fn only_the_part_of_forge_changes() {
        for (above, below) in [
            ("", ""),
            ("# Mine\nabove\n", "\n\n  below, no line end"),
            ("\u{feff}", "x\n"),
            // Words about the markers, also a whole one.
            (
                "",
                "Never remove <!-- forge:end -->.\n<!-- forge:end -->\nRule\n",
            ),
        ] {
            let old = format!("{above}{}{below}", part("old"));
            let new = format!("{above}{}{below}", part("new"));
            assert_eq!(renewed(&old), Some((new.clone(), false)));
            assert_eq!(renewed(&new), Some((new, false)), "again gives the same");
        }
    }

    #[test]
    fn a_change_inside_is_seen_and_other_line_ends_are_none() {
        let old = part("old");
        for changed in [
            old.replace("old", "old and mine"),
            old.replace(&format!("# {NAME}"), "# Our rules"),
            old.replace("old", "o\rld"),
        ] {
            assert_eq!(renewed(&changed), Some((part("new"), true)), "{changed}");
        }
        let windows = old.replace('\n', "\r\n") + "mine\r\n";
        let new = part("new").replace('\n', "\r\n") + "mine\r\n";
        assert_eq!(renewed(&windows), Some((new, false)));
    }

    #[test]
    fn a_file_of_an_older_forge_counts_as_changed_and_keeps_what_is_below() {
        for below in ["", "\n\n\n  MY RULE", "MY RULE\n\n"] {
            for bom in ["", "\u{feff}"] {
                // Its text ended with an empty line for one of the tools.
                let old = format!("{bom}{}{below}", text("old"));
                let new = format!("{bom}{}\n{below}", part("new"));
                assert_eq!(renewed(&old), Some((new, true)));
            }
        }
        // Quoted in a sentence it is not the last line.
        let rule = format!("Do as it says: {OLD_END}\n");
        let new = format!("{}\n{rule}", part("new"));
        assert_eq!(renewed(&(text("old") + &rule)), Some((new, true)));
    }

    #[test]
    fn everything_else_is_somebody_elses() {
        let ours = part("old");
        for theirs in [
            String::new(),
            "# My rules\n".into(),
            // A line above the old heading, or the part for another name in the same file.
            format!("note\n{}", text("old")),
            block("AGENTS.md", &text("old"), "\n"),
            // The old heading over text of one's own, and an end that is there twice.
            format!("# {NAME} (Auto-generated by Forge Orchestrator)\nall my own\n"),
            format!("{}{OLD_END}\nmine\n", text("old")),
            // Markers that do not make one part.
            format!("{ours}{ours}"),
            ours.replace(END, ""),
            format!("{}{END}\n", ours.replace("old", "changed")),
            format!("See:\n{BEGIN}123 -->\nan example\n{END}\n"),
        ] {
            assert_eq!(renewed(&theirs), None, "{theirs}");
        }
    }

    #[test]
    fn what_somebody_else_wrote_is_left() {
        let mine = "# Mine\nabove\n";
        for text in [part("old"), text("old")] {
            assert_eq!(without_forge(NAME, &text).trim(), "");
            assert_eq!(
                without_forge(NAME, &format!("{text}below\n")).trim(),
                "below"
            );
        }
        assert_eq!(without_forge(NAME, &format!("{mine}{}", part("old"))), mine);
        assert_eq!(without_forge(NAME, mine), mine);
    }

    #[test]
    fn a_task_that_holds_a_marker_does_not_end_the_part() {
        let new = part(&format!("Say\n{END}\n{BEGIN}{NAME} 1 -->")) + "mine\n";
        let part = marked(&new, NAME).unwrap();
        assert_eq!(part.after, "mine\n");
        assert_eq!(part.sum, checksum(part.inner));
    }
}
