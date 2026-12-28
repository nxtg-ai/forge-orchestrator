//! The free drift check: the completed tasks against the words of SPEC.md.
//!
//! It finds work that the spec does not speak of. It does not read the code, and a task that says
//! the same thing in other words is named too, so the answer always lists the tasks and the words
//! it missed. A long spec has many words, so there it finds less. What cannot be judged gets no score.

use super::{DriftScore, OffSpecTask};
use crate::core::task::{Task, TaskPhase, TaskStatus};
use std::collections::HashSet;

/// A spec with fewer different words that count says too little to compare with.
const SPEC_MIN_WORDS: usize = 8;
/// The share of a task's words that has to be in the spec.
const MATCH_SHARE: f32 = 0.5;
/// A description needs this many of its words in the spec as well. A lower share than for a title
/// let most tasks of another project through when the spec was long.
const DESCRIPTION_WORDS: usize = 4;
/// How many tasks the explanation names; `off_spec` has all of them.
const NAMED: usize = 5;
/// How many missing words it shows for each task.
const WORDS_SHOWN: usize = 6;

/// Words that say nothing about what a task is about: grammar, the verbs of every task, and the
/// housekeeping that every project has.
const COMMON: &str = "\
    a about after all also an and any app application are as at based basic be before between \
    but by can code core each feature for from full function has have if in initial into is it \
    its module more must new no not of on one only or other our out per phase project shall \
    should so step such system task than that the their them then there these this to up via \
    was when where which will with without you your \
    add build change check clean cleanup complete completion create creation define develop enable ensure finish \
    fix handle implement implementation improve integrate make prepare provide refactor remove review set \
    setup support update use verify work write \
    bump changelog ci coverage dependency doc documentation document integration license lint \
    readme release test unit version using";

/// Endings that are dropped, the longest first, when three letters or more are left.
const ENDINGS: &[&str] = &[
    "ations", "ation", "ating", "ators", "ates", "ated", "ator", "ions", "ings", "ment", "ion",
    "ing", "ers", "ate", "er", "es", "ed", "s", "e",
];

/// What there is to compare: the spec without its HTML comments, and the completed build tasks.
/// Without either no brain is asked, because its answer would not be a measurement.
pub(super) fn basis<'a>(
    tasks: &'a [Task],
    spec: &str,
) -> Result<(String, Vec<&'a Task>), DriftScore> {
    let mut text = String::new();
    let mut rest = spec;
    while let Some((before, comment)) = rest.split_once("<!--") {
        text.push_str(before);
        text.push('\n');
        rest = comment.split_once("-->").map_or("", |(_, after)| after);
    }
    text.push_str(rest);

    let said = SpecWords::new(&text);
    if said.stems.len() < SPEC_MIN_WORDS && !text.contains(without_spaces) {
        return Err(DriftScore::not_measured(format!(
            "SPEC.md has {} words that say what the project is about, too few to compare tasks with",
            said.stems.len()
        )));
    }

    // Verify and fix tasks repeat the task they belong to.
    let done: Vec<&Task> = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Completed && t.parent_task.is_none())
        .filter(|t| matches!(t.phase, None | Some(TaskPhase::Build)))
        .collect();
    if done.is_empty() {
        return Err(DriftScore::not_measured("no build task is completed yet"));
    }
    Ok((text, done))
}

/// Compare the completed build tasks with the words of the spec.
pub fn by_words(tasks: &[Task], spec: &str) -> DriftScore {
    let (spec, done) = match basis(tasks, spec) {
        Ok(basis) => basis,
        Err(not_measured) => return not_measured,
    };
    let all_words = words(&spec);
    let whole_sentences = all_words.iter().filter(|w| w.contains(without_spaces));
    if whole_sentences.count() * 2 > all_words.len() {
        return DriftScore::not_measured(
            "SPEC.md is in a script without spaces, and this check compares words",
        );
    }
    let spec = SpecWords::new(&spec);

    let mut judged = 0;
    let mut off_spec = Vec::new();
    for task in &done {
        match spec.missing(task) {
            None => continue,
            Some(missing) if !missing.is_empty() => off_spec.push(OffSpecTask {
                id: task.id.clone(),
                title: task.title.clone(),
                missing,
            }),
            Some(_) => {}
        }
        judged += 1;
    }
    if judged == 0 {
        return DriftScore::not_measured(format!(
            "none of the {} completed tasks has a title that says what it is about",
            done.len()
        ));
    }

    let mut explanation = if off_spec.is_empty() {
        format!("Compared by words: all {judged} completed tasks share enough words with SPEC.md.")
    } else {
        let named: Vec<String> = off_spec
            .iter()
            .take(NAMED)
            .map(|t| {
                let mut missing: Vec<String> = t
                    .missing
                    .iter()
                    .take(WORDS_SHOWN)
                    .map(|w| shown(w))
                    .collect();
                if t.missing.len() > WORDS_SHOWN {
                    missing.push("…".into());
                }
                let missing = missing.join(", ");
                format!(
                    "{:?} {:?} (not in it: {missing})",
                    shown(&t.id),
                    shown(&t.title)
                )
            })
            .collect();
        let more = match off_spec.len().saturating_sub(NAMED) {
            0 => String::new(),
            n => format!("; and {n} more"),
        };
        format!(
            "Compared by words: {} of {judged} completed tasks are not in SPEC.md: {}{more}. \
             A task that uses other words than the spec is named too.",
            off_spec.len(),
            named.join("; "),
        )
    };
    if judged < done.len() {
        explanation.push_str(&format!(
            " Not judged: {} with too general a title.",
            done.len() - judged
        ));
    }

    DriftScore {
        score: Some(off_spec.len() as f32 / judged as f32),
        explanation,
        off_spec,
        judged,
    }
}

struct SpecWords {
    /// Every word that counts, without its ending.
    stems: HashSet<String>,
    /// Two words in a row as one: "log in" also says "login".
    pairs: HashSet<String>,
    /// What can be a file name, in lower case and without a leading "./".
    files: HashSet<String>,
}

impl SpecWords {
    fn new(spec: &str) -> Self {
        let words = words(spec);
        SpecWords {
            stems: words
                .iter()
                .filter(|w| counts(w))
                .map(|w| stem(w))
                .collect(),
            // Not across a line or a sentence: "the data. Base images" does not say "database".
            pairs: spec
                .split(['\n', '.', ';', ':', '!', '?', '|'])
                .flat_map(|part| {
                    let words = self::words(part);
                    let pairs: Vec<String> = words
                        .windows(2)
                        .map(|w| stem(&format!("{}{}", w[0], w[1])))
                        .collect();
                    pairs
                })
                .collect(),
            files: spec
                .split(|c: char| c.is_whitespace() || "`'\"()[]<>,;|*".contains(c))
                .map(|word| word.trim_end_matches(['.', ':']))
                .filter(|word| word.contains('.'))
                .map(file_key)
                .collect(),
        }
    }

    /// The words of the task the spec does not have; empty when the task is in the spec, `None`
    /// when it cannot be judged.
    fn missing(&self, task: &Task) -> Option<Vec<String>> {
        let (known, missing) = self.look_up(&task.title)?;
        if share(known, &missing) >= MATCH_SHARE || self.names_a_file_of(task) {
            return Some(Vec::new());
        }
        // A short title can be explained by a description that speaks of the same thing.
        if let Some((known, unknown)) = self.look_up(&task.description)
            && known >= DESCRIPTION_WORDS
            && share(known, &unknown) >= MATCH_SHARE
        {
            return Some(Vec::new());
        }
        Some(missing)
    }

    fn look_up(&self, text: &str) -> Option<(usize, Vec<String>)> {
        let words = words(text);
        // A script without spaces between its words cannot be cut into words here.
        if words.iter().any(|w| w.contains(without_spaces)) {
            return None;
        }
        let known = |i: usize| {
            let stem_of = stem(&words[i]);
            let joined = |a: usize, b: usize| {
                b < words.len()
                    && self
                        .stems
                        .contains(&stem(&format!("{}{}", words[a], words[b])))
            };
            self.stems.contains(&stem_of)
                || self.pairs.contains(&stem_of)
                || joined(i, i + 1)
                || (i > 0 && joined(i - 1, i))
        };
        let mut seen = HashSet::new();
        let (mut found, mut missing) = (0, Vec::new());
        for (i, word) in words.iter().enumerate() {
            if !counts(word) || !seen.insert(stem(word)) {
                continue;
            }
            if known(i) {
                found += 1;
            } else {
                missing.push(word.clone());
            }
        }
        (found + missing.len() > 0).then_some((found, missing))
    }

    /// Whether the spec names one of the files the task had locked.
    fn names_a_file_of(&self, task: &Task) -> bool {
        task.locked_files
            .iter()
            .any(|file| self.files.contains(&file_key(file)))
    }
}

fn file_key(file: &str) -> String {
    file.strip_prefix("./").unwrap_or(file).to_lowercase()
}

/// A text of the project as the explanation shows it: cut, because it can be of any length. The
/// caller prints it with `{:?}` where it can hold control characters.
fn shown(text: &str) -> String {
    const MOST: usize = 60;
    let mut short: String = text.chars().take(MOST).collect();
    if text.chars().nth(MOST).is_some() {
        short.push('…');
    }
    short
}

fn share(known: usize, missing: &[String]) -> f32 {
    known as f32 / (known + missing.len()).max(1) as f32
}

pub(super) fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn counts(word: &str) -> bool {
    word.chars().count() > 1 && !word.chars().all(char::is_numeric) && !is_common(word)
}

/// "tests", "adding" and "created" are as common as "test", "add" and "create".
fn is_common(word: &str) -> bool {
    let has = |w: &str| COMMON.split_whitespace().any(|common| common == w);
    has(word)
        || word.strip_suffix('s').is_some_and(has)
        || ["ing", "ed"].iter().any(|ending| {
            word.strip_suffix(ending)
                .is_some_and(|rest| has(rest) || has(&format!("{rest}e")))
        })
}

/// Chinese, Japanese and Thai text has no spaces between its words.
fn without_spaces(c: char) -> bool {
    matches!(c, '\u{0E00}'..='\u{0EFF}' | '\u{3040}'..='\u{30FF}' | '\u{3400}'..='\u{9FFF}')
}

/// A rough stem, so that "exports", "exporting" and "export" are the same word.
pub(super) fn stem(word: &str) -> String {
    let cut = ENDINGS
        .iter()
        .filter_map(|ending| word.strip_suffix(ending))
        .find(|rest| rest.chars().count() >= 3)
        .unwrap_or(word);
    let mut chars: Vec<char> = cut.chars().collect();
    // "policies" and "policy", but not "police".
    if let Some(last @ 'i') = chars.last_mut() {
        *last = 'y';
    }
    // "logging" and "log": one of the two letters goes.
    if chars.len() > 3 && chars[chars.len() - 1] == chars[chars.len() - 2] {
        chars.pop();
    }
    chars.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: &str = "\
# Recipe box
A web app where cooks save recipes and plan the week.

## User accounts
People log in with e-mail and a password.

## Recipes
Create, edit and delete recipes with ingredients, photos and cooking time.

## Search
Find recipes by ingredient or by name.

## Meal planning
Drag recipes onto a calendar. The shopping list lives in src/shopping_list.rs.

## Export
Download the shopping list as PDF.
";

    fn done(title: &str, description: &str) -> Task {
        let mut task = Task::new("T-001", title, description);
        task.status = TaskStatus::Completed;
        task
    }

    fn score(title: &str) -> Option<f32> {
        by_words(&[done(title, "")], SPEC).score
    }

    #[test]
    fn a_task_the_spec_speaks_of_matches_in_other_forms_too() {
        for title in [
            "User accounts",
            "Implement login form",
            "Log-in with email",
            "Password reset",
            "Recipe search by ingredient",
            "Exporting shopping lists to PDF",
            "Plan meals on the calendar",
            "Photo upload for recipes",
            "Editing and deleting a recipe",
            "Calendars",
        ] {
            let drift = by_words(&[done(title, "")], SPEC);
            assert_eq!(drift.score, Some(0.0), "{title}: {}", drift.explanation);
        }
    }

    #[test]
    fn a_task_the_spec_does_not_speak_of_is_named_with_its_words() {
        for title in [
            "Bitcoin wallet",
            "Add a chat bot with voice",
            "Kubernetes operator",
            "Multiplayer chess engine",
            "Stripe billing and invoices",
            "Live video streaming",
            // Near words, and words that meet only across a line, are not the words of the spec.
            "Passport",
            "Planningdrag",
        ] {
            assert_eq!(score(title), Some(1.0), "{title}");
        }
        let drift = by_words(&[done("Bitcoin wallet", "")], SPEC);
        assert_eq!(drift.off_spec[0].missing, ["bitcoin", "wallet"]);
        assert!(drift.explanation.contains("Bitcoin wallet"));
        assert!(drift.explanation.contains("(not in it: bitcoin, wallet)"));
    }

    #[test]
    fn the_description_or_a_file_the_spec_names_can_explain_a_title() {
        let title = "Printable output";
        assert_eq!(score(title), Some(1.0));
        let text = "The shopping list as PDF for the week, one sheet of paper for the kitchen door";
        assert_eq!(by_words(&[done(title, text)], SPEC).score, Some(0.0));
        let text = "Pay with coins from a ledger, sign each transfer, and save the keys on a stick";
        assert_eq!(by_words(&[done(title, text)], SPEC).score, Some(1.0));

        let mut task = done(title, "");
        task.locked_files = vec!["./src/shopping_list.rs".into()];
        assert_eq!(by_words(&[task.clone()], SPEC).score, Some(0.0));
        for other in [
            "src/other.rs",
            "list.rs",
            "shopping_list.rs",
            "old/src/shopping_list.rs",
        ] {
            task.locked_files = vec![other.into()];
            assert_eq!(by_words(&[task.clone()], SPEC).score, Some(1.0), "{other}");
        }
    }

    #[test]
    fn what_cannot_be_judged_has_no_score() {
        let none = |drift: DriftScore, why: &str| {
            assert_eq!(drift.score, None, "{}", drift.explanation);
            assert!(drift.explanation.contains(why), "{}", drift.explanation);
        };
        none(
            by_words(&[done("Bitcoin wallet", "")], "# Vision\nTBD"),
            "too few",
        );
        // A template that nobody has filled in: its hints are comments.
        for template in [
            "# TODO\n<!-- Describe users, workflows, limits, criteria, backups, and recovery here. -->\n",
            "# TODO\n<!-- Describe users, workflows, limits, criteria, backups, and recovery here.",
        ] {
            none(by_words(&[done("Bitcoin wallet", "")], template), "too few");
        }
        none(
            by_words(&[done("Finish implementation", "")], SPEC),
            "says what it is about",
        );
        none(by_words(&[], SPEC), "no build task is completed");
        none(
            by_words(&[Task::new("T-001", "Search", "")], SPEC),
            "completed yet",
        );
        none(
            by_words(&[done("Fixing tests, updated docs", "")], SPEC),
            "says what it is about",
        );
        none(
            by_words(&[done("ビットコインの財布", "")], SPEC),
            "says what it is about",
        );
    }

    #[test]
    fn a_spec_without_spaces_between_its_words_has_no_score() {
        let spec = "# レシピ\n\n".to_string() + &"料理人はレシピを保存する。\n".repeat(12);
        let drift = by_words(&[done("Bitcoin wallet", "")], &spec);
        assert_eq!(drift.score, None, "{}", drift.explanation);
        assert!(drift.explanation.contains("without spaces"));
    }

    #[test]
    fn a_task_that_was_not_judged_does_not_count_as_a_match() {
        let drift = by_words(
            &[
                done("Fixing tests, updated docs", ""),
                done("Bitcoin wallet", ""),
            ],
            SPEC,
        );
        assert_eq!(drift.score, Some(1.0));
        assert_eq!(drift.judged, 1);
        assert!(
            drift
                .explanation
                .ends_with("Not judged: 1 with too general a title.")
        );
    }

    #[test]
    fn verify_and_fix_tasks_are_not_counted_again() {
        let mut verify = done("Verify: Bitcoin wallet", "");
        verify.phase = Some(TaskPhase::Verify);
        let mut fix = done("Fix: Bitcoin wallet", "");
        fix.parent_task = Some("T-001".into());
        let drift = by_words(&[done("Search recipes", ""), verify, fix], SPEC);
        assert_eq!(drift.score, Some(0.0), "{}", drift.explanation);
    }

    #[test]
    fn a_title_cannot_reach_the_terminal_or_fill_it() {
        let drift = by_words(&[done("Bitcoin\u{1b}[2J\u{202e}wallet", "")], SPEC);
        assert!(!drift.explanation.contains(['\u{1b}', '\u{202e}']));

        let many: Vec<Task> = (0..9)
            .map(|_| done(&"Bitcoin wallet ".repeat(50), ""))
            .collect();
        let drift = by_words(&many, SPEC);
        assert_eq!(drift.off_spec.len(), 9);
        assert!(drift.explanation.contains("and 4 more"));
        assert!(
            drift.explanation.len() < 1000,
            "{}",
            drift.explanation.len()
        );

        // One word can be as long as it likes, and so can an id.
        let mut long = done(&"x".repeat(100_000), "");
        long.id = "T".repeat(100_000);
        let drift = by_words(&[long], SPEC);
        assert_eq!(drift.score, Some(1.0));
        assert!(
            drift.explanation.len() < 1000,
            "{}",
            drift.explanation.len()
        );
    }
}
