//! What a person wrote under the headings of a spec.

use crate::core::task::SpecText;
use crate::core::whole_file::checksum;
use std::collections::HashMap;

/// What `forge plan` puts between the spec and the list of source files.
pub(crate) const AFTER_SPEC: &str = "\n\n---\n\nEXISTING CODEBASE INVENTORY:";
/// How much of a section goes into its task: the text, and the acceptance points, each.
const MOST: usize = 4000;

/// A heading `## ...` with what stands below it.
#[derive(Debug, Default)]
pub(crate) struct Section {
    pub title: String,
    pub files: Vec<String>,
    /// The points under "Acceptance criteria".
    pub points: Vec<String>,
    /// The names in the lines `Depends on: ...`, as they are written.
    pub order: Vec<String>,
    /// Everything else, and what tells whether the section changed. `None` when nothing stands there.
    pub text: Option<SpecText>,
}

/// A heading or a title, whatever its spaces and capitals.
pub(crate) fn key(title: &str) -> String {
    let words: Vec<&str> = title.split_whitespace().collect();
    words.join(" ").to_lowercase()
}

/// The sections of a spec. A `## ` inside a code block is no heading.
pub(crate) fn sections(spec: &str) -> Vec<Section> {
    let spec = spec.split(AFTER_SPEC).next().unwrap_or_default();
    let spec = spec.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = spec.lines().collect();
    let code = in_code(&lines);
    let mut found: Vec<(Section, Vec<(&str, bool)>)> = Vec::new();
    let (mut in_task, mut in_text) = (false, false);
    for (line, code) in lines.into_iter().zip(code) {
        if let Some(title) = line.strip_prefix("## ").filter(|_| !code) {
            let title = title.trim();
            in_task = title != "Source Files" && title != "Test Files";
            in_text = in_task;
            if in_task {
                let title = title.to_string();
                found.push((
                    Section {
                        title,
                        ..Section::default()
                    },
                    Vec::new(),
                ));
            }
            continue;
        }
        // The title of another document or part ends the text.
        in_text &= code || !line.starts_with("# ");
        let Some((section, body)) = found.last_mut().filter(|_| in_task) else {
            continue;
        };
        match files_line(line).filter(|_| !code) {
            Some(names) => section.files.extend(names.into_iter().map(String::from)),
            None if in_text => body.push((line.trim_end(), code)),
            None => {}
        }
    }
    let parts = found.into_iter().map(|(mut section, body)| {
        section.read(&body);
        section
    });
    parts.collect()
}

/// The text for the one task of a spec without headings, when its description cannot hold it.
pub(crate) fn whole(spec: &str) -> Option<SpecText> {
    let spec = spec.split(AFTER_SPEC).next().unwrap_or_default();
    let spec = clean(&spec.replace("\r\n", "\n").replace('\r', "\n"));
    (spec.chars().count() > 500).then(|| SpecText {
        text: cut(&spec),
        seen: checksum(&spec),
    })
}

impl Section {
    fn read(&mut self, body: &[(&str, bool)]) {
        let all: Vec<&str> = body.iter().map(|(line, _)| *line).collect();
        let all = clean(&all.join("\n"));
        if all.is_empty() {
            return;
        }
        let mut text: Vec<&str> = Vec::new();
        let mut i = 0;
        while i < body.len() {
            let (line, code) = body[i];
            i += 1;
            if code {
                text.push(line);
            } else if line.is_empty() && text.last().is_none_or(|l| l.is_empty()) {
                // One is enough where a line was taken out.
            } else if let Some(names) = labelled(line, &["depends on"]) {
                self.order.push(names.to_string());
            } else if let Some((points, next)) = points(body, i - 1) {
                self.points.extend(points);
                i = next;
            } else {
                text.push(line);
            }
        }
        // A line that only separates this section from the next one says nothing.
        while text.last().is_some_and(|l| l.is_empty() || *l == "---") {
            text.pop();
        }
        shorten(&mut self.points);
        self.text = Some(SpecText {
            text: cut(&clean(&text.join("\n"))),
            seen: checksum(&all),
        });
    }
}

/// Which lines stand in a code block. One that is never closed is none, or it would hide every heading
/// after it.
fn in_code(lines: &[&str]) -> Vec<bool> {
    let fence = |line: &str| {
        let line = line.trim_start();
        let mark = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
        let rest = line.trim_start_matches(mark);
        let long = line.len() - rest.len();
        // A line with ``` twice is code within a line.
        (long >= 3 && !rest.contains('`')).then(|| (mark, long, rest.trim().is_empty()))
    };
    let mut code = vec![false; lines.len()];
    let mut i = 0;
    while i < lines.len() {
        if let Some((mark, long, _)) = fence(lines[i]) {
            let ends = |line: &&str| {
                fence(line).is_some_and(|(m, l, bare)| m == mark && l >= long && bare)
            };
            if let Some(n) = lines[i + 1..].iter().position(ends) {
                code[i..=i + 1 + n].fill(true);
                i += 1 + n;
            }
        }
        i += 1;
    }
    code
}

/// What stands behind one of these labels at the start of a line, also in bold or as a list entry.
fn labelled<'a>(line: &'a str, labels: &[&str]) -> Option<&'a str> {
    let line = line.trim_start_matches([' ', '\t', '-', '*']);
    let (label, rest) = line.split_once(':')?;
    let label = key(label.trim_end_matches('*'));
    labels
        .contains(&label.as_str())
        .then(|| rest.trim_start_matches('*').trim())
}

/// The names in a line `Files: src/a.rs, src/b.rs` of a spec, also as a list entry or in bold.
fn files_line(line: &str) -> Option<Vec<&str>> {
    labelled(line, &["files"]).map(file_names)
}

/// The names in `src/a.rs, src/b.rs`, as a person writes them in a spec or behind `forge task files`.
pub(crate) fn file_names(names: &str) -> Vec<&str> {
    let names = names.split(',').map(|name| name.trim().trim_matches('`'));
    names.filter(|name| !name.is_empty()).collect()
}

/// Whether the line says which task comes first.
pub(crate) fn is_order(line: &str) -> bool {
    labelled(line, &["depends on"]).is_some()
}

const ACCEPTANCE: [&str; 4] = [
    "acceptance criteria",
    "acceptance criterion",
    "acceptance points",
    "acceptance",
];

/// The list below the line `at`, when that line announces acceptance points, and where it ends.
fn points(body: &[(&str, bool)], at: usize) -> Option<(Vec<String>, usize)> {
    let head = body[at].0.trim();
    let bare = head.trim_matches(['#', '*', '_', '-', ' ', ':']);
    let mut found: Vec<String> = Vec::new();
    if !ACCEPTANCE.contains(&key(bare).as_str()) {
        let point = labelled(head, &ACCEPTANCE).filter(|point| !point.is_empty())?;
        found.push(clean(point));
    }
    let mut i = at + 1;
    let mut end = i;
    while let Some((line, code)) = body.get(i) {
        i += 1;
        if line.is_empty() {
            continue;
        }
        let more = line.starts_with([' ', '\t']) && !found.is_empty();
        match entry(line).filter(|_| !code) {
            Some(point) => found.push(clean(point)),
            None if more || (*code && !found.is_empty()) => {
                let last = found.last_mut()?;
                last.push(' ');
                last.push_str(clean(line).trim());
            }
            None => break,
        }
        end = i;
    }
    found.retain(|point| !point.is_empty());
    (!found.is_empty()).then_some((found, end))
}

/// The words of a list entry: `- a`, `* a`, `1. a`, `- [ ] a`.
fn entry(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let rest = line.strip_prefix(['-', '*', '+']).or_else(|| {
        let digits = line.trim_start_matches(|c: char| c.is_ascii_digit());
        (digits.len() < line.len()).then(|| digits.strip_prefix(['.', ')']))?
    })?;
    let rest = rest.strip_prefix([' ', '\t'])?.trim_start();
    let boxed = ["[ ]", "[x]", "[X]"]
        .iter()
        .find_map(|b| rest.strip_prefix(b));
    Some(boxed.unwrap_or(rest).trim())
}

/// Without the characters that steer a terminal.
fn clean(text: &str) -> String {
    let text: String = text
        .chars()
        .filter(|c| matches!(c, '\n' | '\t') || !c.is_control())
        .collect();
    text.trim_matches('\n').trim_end().to_string()
}

fn cut(text: &str) -> String {
    let Some((at, _)) = text.char_indices().nth(MOST) else {
        return text.to_string();
    };
    let start = &text[..at];
    // Whole lines, but a long paragraph without a line end is cut between two words.
    let near = |end: Option<usize>| end.filter(|end| start.len() - end < start.len() / 10);
    let end = near(start.rfind('\n')).or_else(|| start.rfind([' ', '\n']));
    let start = end.map_or(start, |end| &start[..end]);
    // A code block that is cut open would take the note into it.
    let lines: Vec<&str> = start.lines().chain(["```"]).collect();
    let open = in_code(&lines).last() == Some(&true);
    let close = if open { "\n```" } else { "" };
    format!("{start}{close}\n\n(Cut here. The rest stands in the spec, under this heading.)")
}

fn shorten(points: &mut Vec<String>) {
    let mut long = 0;
    let too_long = points.iter().position(|point| {
        long += point.chars().count();
        long > MOST
    });
    if let Some(n) = too_long {
        points.truncate(n);
        points.push("The further points stand in the spec, under this heading".into());
    }
}

/// For each section the ones it waits for, as numbers. A name that no heading has, one that two
/// headings have, and a circle are errors: the plan would start something too early, or never.
pub(crate) fn order(sections: &[Section]) -> anyhow::Result<Vec<Vec<usize>>> {
    let plain = |name: &str| {
        let name = key(&name.replace(['`', '*', '"'], ""));
        let name = name.trim_start_matches(['#', ' ']);
        name.trim_end_matches(['.', ' ']).to_string()
    };
    let mut headings: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, section) in sections.iter().enumerate() {
        headings.entry(plain(&section.title)).or_default().push(i);
    }
    let mut waits: Vec<Vec<usize>> = Vec::new();
    for section in sections {
        let mut before: Vec<usize> = Vec::new();
        for line in &section.order {
            // A heading can hold a comma itself, so the longest name counts.
            let parts: Vec<&str> = line.split(',').collect();
            let mut from = 0;
            while from < parts.len() {
                let named = (from + 1..=parts.len()).rev().find_map(|to| {
                    let name = plain(&parts[from..to].join(","));
                    headings.get(&name).map(|found| (to, found))
                });
                let part = parts[from].trim();
                match named {
                    Some((to, found)) => {
                        anyhow::ensure!(
                            found.len() == 1,
                            "\"Depends on: {line}\" under \"{}\": more than one heading is called \
                             \"{}\". Give them different names",
                            section.title,
                            sections[found[0]].title
                        );
                        before.extend(found);
                        from = to;
                    }
                    None if ["", "-", "none", "nothing"].contains(&plain(part).as_str()) => {
                        from += 1;
                    }
                    None => anyhow::bail!(
                        "\"Depends on: {line}\" under \"{}\": no heading of the spec is called \"{part}\". \
                         Write the name as it stands behind the ##. If it is no part of this spec, use other \
                         words, such as \"Needs: {part}\"",
                        section.title
                    ),
                }
            }
        }
        before.sort_unstable();
        before.dedup();
        waits.push(before);
    }
    if let Some(circle) = circle(waits.len(), |i| waits[i].clone()) {
        let names: Vec<String> = circle
            .iter()
            .map(|i| format!("\"{}\"", sections[*i].title))
            .collect();
        anyhow::bail!(
            "The lines \"Depends on:\" go in a circle: {}. None of them could ever start",
            names.join(" waits for ")
        );
    }
    Ok(waits)
}

/// A way from one of `0..n` back to itself, if there is one.
pub(crate) fn circle(n: usize, waits: impl Fn(usize) -> Vec<usize>) -> Option<Vec<usize>> {
    let mut done = vec![false; n];
    for start in 0..n {
        let mut way = vec![(start, waits(start))];
        while let Some((at, next)) = way.last_mut() {
            let at = *at;
            let Some(to) = next.pop() else {
                done[at] = true;
                way.pop();
                continue;
            };
            if let Some(from) = way.iter().position(|(i, _)| *i == to) {
                let mut circle: Vec<usize> = way[from..].iter().map(|(i, _)| *i).collect();
                circle.push(to);
                return Some(circle);
            }
            if !done[to] {
                way.push((to, waits(to)));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn only(body: &str) -> Section {
        let mut found = sections(&format!("# S\n\n## One\n{body}"));
        assert_eq!(found.len(), 1, "{body}");
        found.remove(0)
    }

    fn text(body: &str) -> String {
        only(body).text.map(|t| t.text).unwrap_or_default()
    }

    #[test]
    fn a_section_keeps_its_words_and_gives_away_the_rest() {
        let one = only(
            "\nIt keeps the items.\n\n- Files: `a.rs`, b.rs\n**Depends on:** Two\n\n### More\n- x\n\n---\n",
        );
        assert_eq!(one.files, ["a.rs", "b.rs"]);
        assert_eq!(one.order, ["Two"]);
        let text = one.text.unwrap().text;
        assert_eq!(text, "It keeps the items.\n\n### More\n- x");
        for nothing in ["", "\n\n", "Files: a.rs\n"] {
            assert_eq!(only(nothing).text, None, "{nothing:?}");
        }
        // The next document, the list of source files and an intro are no text of it.
        assert_eq!(text_of_first("intro\n## One\na\n# Two\nb\n"), "a");
        assert_eq!(
            text_of_first(&format!("## One\na{AFTER_SPEC}\n\n- b.rs")),
            "a"
        );
    }

    fn text_of_first(spec: &str) -> String {
        sections(spec).remove(0).text.unwrap().text
    }

    #[test]
    fn what_steers_a_terminal_does_not_come_along() {
        let body = "red \u{1b}[31mword\u{7} \u{9b}2J\r\n\tcode\rlast\u{0}\r\n";
        assert_eq!(text(body), "red [31mword 2J\n\tcode\nlast");
        assert_eq!(
            only("a\r\nb\r\n").text,
            only("a\nb\n").text,
            "Windows line ends are no other text"
        );
    }

    #[test]
    fn a_heading_in_a_code_block_is_none() {
        for (open, close) in [("```", "```"), ("~~~sh", "~~~~"), ("  ```md", "```")] {
            let body =
                format!("{open}\n## No\nFiles: no.rs\nDepends on: No\n{close}\nFiles: a.rs\n");
            let one = only(&body);
            assert_eq!(one.files, ["a.rs"]);
            assert!(one.order.is_empty());
            assert!(one.text.unwrap().text.contains("## No\nFiles: no.rs"));
        }
        // Not closed, or within a line: the headings after it stay.
        for body in [
            "```\n## Two\n",
            "```a``` b\n## Two\n```c```\n",
            "```\n~~~\n## Two\n",
        ] {
            assert_eq!(sections(&format!("## One\n{body}")).len(), 2, "{body}");
        }
    }

    #[test]
    fn acceptance_points_as_people_write_them() {
        for head in [
            "### Acceptance Criteria",
            "**Acceptance criteria:**",
            "Acceptance:",
            "- Acceptance criteria:",
        ] {
            let one = only(&format!(
                "Text.\n\n{head}\n\n- [ ] first\n  goes on\n- [x] second\n\n1. third\n  * fourth\n\nMore text.\n"
            ));
            let points = ["first goes on", "second", "third", "fourth"];
            assert_eq!(one.points, points, "{head}");
            assert_eq!(one.text.unwrap().text, "Text.\n\nMore text.", "{head}");
        }
        assert_eq!(only("Acceptance: it is there\n").points, ["it is there"]);
        // No list, so it is text like any other.
        for body in [
            "### Acceptance criteria\n\nSee the wiki.",
            "Acceptance is hard: yes",
        ] {
            assert!(only(body).points.is_empty());
            assert_eq!(text(body), body);
        }
    }

    #[test]
    fn a_long_text_is_cut_and_says_so() {
        let line = "ä word and more\n";
        let long = line.repeat(400);
        let one = only(&format!(
            "{long}\nAcceptance:\n{}",
            "- point point\n".repeat(400)
        ));
        let text = one.text.unwrap().text;
        assert!(text.chars().count() < MOST + 100 && text.contains("(Cut here."));
        let last = text.lines().rev().nth(2).unwrap();
        assert_eq!(last, line.trim_end(), "whole lines only");
        assert!(one.points.len() < 400 && one.points.last().unwrap().contains("spec"));
        // What was cut off still counts as a change.
        let other = only(&format!(
            "{long}x\nAcceptance:\n{}",
            "- point point\n".repeat(400)
        ));
        assert_ne!(other.text.unwrap().seen, only(&long).text.unwrap().seen);

        // One paragraph without a line end, as assistants write it.
        let one_line = text_of_first(&format!("## One\nshort\n{}", "ä words ".repeat(900)));
        let kept = one_line.split("\n\n(Cut").next().unwrap();
        assert!(kept.chars().count() > MOST - 10, "{}", kept.len());
        assert!(
            kept.ends_with("words") || kept.ends_with(" ä"),
            "between two words"
        );
        let no_space = text_of_first(&format!("## One\n{}", "x".repeat(MOST + 9)));
        assert_eq!(no_space.split('\n').next().unwrap().len(), MOST);

        let code = only(&format!("```\n{long}```\nafter\n")).text.unwrap().text;
        assert!(code.contains("\n```\n\n(Cut here."), "the block is closed");
        assert_eq!(whole("short"), None);
        assert!(whole(&long).unwrap().text.contains("(Cut here."));
    }

    fn waits(spec: &str) -> Result<Vec<Vec<usize>>, String> {
        order(&sections(spec)).map_err(|e| e.to_string())
    }

    #[test]
    fn the_order_is_read_by_the_names_of_the_headings() {
        let spec = "## Search, sort and filter\n## Login\n## `Pay` now\n## Cart\nDepends on: ";
        for (line, before) in [
            ("Login", vec![1]),
            ("search,  sort and FILTER", vec![0]),
            ("Login, Search, sort and filter", vec![0, 1]),
            ("`Search, sort and filter`, Login.", vec![0, 1]),
            ("Pay now\n- Depends on: Login", vec![1, 2]),
            ("none", vec![]),
            ("-", vec![]),
            ("", vec![]),
        ] {
            let got = waits(&format!("{spec}{line}\n"));
            assert_eq!(got.unwrap()[3], before, "{line}");
        }
        assert_eq!(
            waits("## A\nIt depends on: B\n").unwrap(),
            [Vec::<usize>::new()]
        );

        let error = waits(&format!("{spec}Logn, Login\n")).unwrap_err();
        assert!(
            error.contains("\"Logn\"") && error.contains("\"Cart\""),
            "{error}"
        );
        assert!(error.contains("\"Needs: Logn\""), "{error}");
        let error = waits("## A\nDepends on: B\n## B\n## b\n").unwrap_err();
        assert!(error.contains("more than one heading"), "{error}");
        let error = waits("## A\nDepends on: C\n## B\nDepends on: A\n## C\nDepends on: B\n");
        let error = error.unwrap_err();
        assert!(
            error.contains("circle") && error.contains("\"C\" waits for \"B\""),
            "{error}"
        );
        assert!(waits("## A\nDepends on: a\n").is_err(), "on itself");
    }
}
