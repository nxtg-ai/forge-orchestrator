//! `forge plan --generate` in a project that has a plan: what is new, what changed, what is there already.

use crate::brain::spec::{AFTER_SPEC, key};
use crate::core::task::{SpecText, Task, TaskPhase, TaskStatus};
use std::collections::{HashMap, HashSet};

/// The title of the one task for a spec without headings.
const WHOLE_SPEC: &str = "Implement specification";
/// What the default brain puts before the heading, as the description of a task.
const WORDS: [&str; 2] = ["Implement: ", "Review existing implementation of: "];

/// A plan that is made again, compared with the tasks that are there.
#[derive(Debug, Default)]
pub struct Again {
    /// Tasks that are not there yet, with ids that follow the last one.
    pub new: Vec<Task>,
    /// Open tasks for which the spec says something else now.
    pub changed: Vec<Change>,
    /// Open tasks with files that the spec does not name, such as those somebody added by hand.
    pub more: Vec<(String, Vec<String>)>,
    /// How many of the planned tasks are there already.
    pub known: usize,
    /// Open tasks of the plan that the spec no longer names.
    pub gone: Vec<String>,
    /// Open tasks of a plan that the default brain cannot have made: no heading fits them.
    pub unknown: Vec<String>,
    /// Open tasks whose text in the spec is another one than they were made from.
    pub other_text: Vec<String>,
    /// Finished ones with another text now.
    pub finished_text: Vec<String>,
    /// Open tasks that never took a text over, while the spec has one for them.
    pub no_text: Vec<String>,
    /// Open tasks that an older forge planned as a review of what is there, while the heading asks for
    /// something new.
    pub other_kind: Vec<String>,
    /// Each task that is there with what the default brain would make of its heading now.
    pub pairs: Vec<(String, Task)>,
}

/// What an open task takes over from the spec: only what differs.
#[derive(Debug)]
pub struct Change {
    pub id: String,
    pub files: Option<Vec<String>>,
    /// The whole spec, for the one task of a spec without headings.
    pub text: Option<(String, Option<SpecText>)>,
}

/// The checksum of what the spec says, and of nothing.
fn seen(text: Option<&SpecText>) -> &str {
    text.map_or("", |text| &text.seen)
}

/// Whether the default brain made a review of this heading once, in its own words, and would not today.
/// The other way round is no reason for a word: written code makes a review of a heading that is open.
fn was_a_review(old: &Task, now: &Task) -> bool {
    let kind = |t: &Task| t.task_type.as_deref() == Some("review");
    by_default_brain(old) && kind(old) && !kind(now)
}

/// What the spec says now goes into the task: its text, and the acceptance points and the order as far as
/// the spec names them or named them before. Returns what was replaced, or `None` when nothing is new.
pub fn take_text(task: &mut Task, now: &Task) -> Option<Vec<String>> {
    let before = task.clone();
    if was_a_review(task, now) {
        task.description = now.description.clone();
        task.task_type = now.task_type.clone();
    }
    let named_before = task.spec_text.is_some();
    task.spec_text = Some(now.spec_text.clone().unwrap_or_else(|| SpecText {
        text: String::new(),
        seen: String::new(),
    }));
    if named_before || !now.acceptance_criteria.is_empty() {
        task.acceptance_criteria = now.acceptance_criteria.clone();
    }
    if named_before || !now.depends_on.is_empty() {
        task.depends_on = now.depends_on.clone();
    }
    let mut gone = Vec::new();
    if before.description != task.description || before.task_type != task.task_type {
        let kind = |t: &Task| t.task_type.clone().unwrap_or_default();
        gone.push(format!(
            "{} (now a task of type {})",
            before.description,
            kind(task)
        ));
    }
    let text = |t: &Task| {
        t.spec_text
            .as_ref()
            .map_or(String::new(), |s| s.text.clone())
    };
    if text(&before) != text(task) {
        gone.extend(text(&before).lines().map(String::from));
    }
    if before.acceptance_criteria != task.acceptance_criteria {
        gone.extend(before.acceptance_criteria.iter().map(|c| format!("- {c}")));
    }
    if before.depends_on != task.depends_on && !before.depends_on.is_empty() {
        gone.push(format!("Depends on: {}", before.depends_on.join(", ")));
    }
    let same = before.spec_text == task.spec_text
        && before.task_type == task.task_type
        && before.description == task.description
        && before.acceptance_criteria == task.acceptance_criteria
        && before.depends_on == task.depends_on;
    (!same).then_some(gone)
}

/// The task keeps its own words: from now on only another change of the spec is worth a line.
pub fn keep_words(task: &mut Task, now: &Task) -> bool {
    let text = task
        .spec_text
        .as_ref()
        .map_or(String::new(), |s| s.text.clone());
    let seen = seen(now.spec_text.as_ref()).to_string();
    let kept = Some(SpecText { text, seen });
    let other = task.spec_text != kept;
    task.spec_text = kept;
    other
}

/// Whether one of these files is missing in the task. A task may name more than the spec.
pub fn lacks_one_of(task: &Task, files: &[String]) -> bool {
    files.iter().any(|file| !task.locked_files.contains(file))
}

pub fn is_finished(task: &Task) -> bool {
    matches!(task.status, TaskStatus::Completed | TaskStatus::Failed)
}

/// A task that a plan can have made, or somebody by hand: not a check, a fix or a part of another task.
pub fn is_planned(task: &Task) -> bool {
    task.id.starts_with("T-")
        && task.parent_task.is_none()
        && !matches!(task.phase, Some(TaskPhase::Verify | TaskPhase::Fix))
}

/// The heading in the description, when it is worded as the default brain does it.
fn heading(task: &Task) -> Option<&str> {
    WORDS.iter().find_map(|w| task.description.strip_prefix(w))
}

/// Whether this task is as the default brain made it. It takes the title from the heading and always
/// puts the same words before it, so its tasks can be compared with the headings of a spec.
fn by_default_brain(task: &Task) -> bool {
    task.title == WHOLE_SPEC || heading(task) == Some(task.title.as_str())
}

/// The heading that a task which is there stands for. Somebody can have changed its title or its
/// description by hand; the other one still says it.
fn key_of(task: &Task, asked: &HashMap<String, usize>) -> String {
    let title = key(&task.title);
    match heading(task).map(key) {
        Some(heading) if !asked.contains_key(&title) && asked.contains_key(&heading) => heading,
        _ => title,
    }
}

/// The same text of a spec without headings. Up to v1.9.0 the list of source files could follow it.
fn same_spec(old: &str, new: &str) -> bool {
    old.strip_prefix(new).is_some_and(|rest| {
        rest.is_empty() || rest.starts_with(AFTER_SPEC) || AFTER_SPEC.starts_with(rest)
    })
}

/// Compares `wanted`, as the brain made it, with the tasks that are there. Two tasks are the same when
/// their titles are. `same_words`: the brain takes titles and files from the spec, so another list of
/// files means that the spec changed.
pub fn compare(existing: &[Task], wanted: Vec<Task>, next: u32, same_words: bool) -> Again {
    let mut asked: HashMap<String, usize> = HashMap::new();
    for task in &wanted {
        *asked.entry(key(&task.title)).or_default() += 1;
    }
    let mut there: HashMap<String, Vec<&Task>> = HashMap::new();
    for task in existing.iter().filter(|t| is_planned(t)) {
        there.entry(key_of(task, &asked)).or_default().push(task);
    }

    let mut again = Again::default();
    let mut ids: HashMap<String, String> = HashMap::new();
    let mut nth: HashMap<String, usize> = HashMap::new();
    for mut task in wanted {
        let name = key(&task.title);
        let n = nth.entry(name.clone()).or_default();
        let olds: &[&Task] = there.get(&name).map_or(&[], Vec::as_slice);
        // A heading that stands in the spec once can be there as several tasks: an older forge added
        // every task again. All of them are for the same files.
        let mut same: Vec<&Task> = match asked[&name] {
            1 => olds.to_vec(),
            _ => olds.get(*n).copied().into_iter().collect(),
        };
        *n += 1;
        let mut other_text = false;
        if task.title == WHOLE_SPEC {
            let seen = |t: &Task| t.spec_text.as_ref().map(|s| s.seen.clone());
            let equal = |old: &&Task| {
                same_spec(&old.description, &task.description)
                    && (old.spec_text.is_none() || seen(old) == seen(&task))
            };
            if same.iter().any(equal) {
                same.retain(equal);
                other_text = same.iter().any(|old| seen(old) != seen(&task));
            } else {
                same.retain(|old| !is_finished(old));
                same.truncate(1);
                other_text = true;
            }
        }
        let Some(first) = same.first() else {
            let id = format!("T-{:03}", next as usize + again.new.len());
            ids.insert(std::mem::replace(&mut task.id, id.clone()), id);
            again.new.push(task);
            continue;
        };
        ids.insert(task.id.clone(), first.id.clone());
        again.known += 1;
        for old in &same {
            again.pairs.push((old.id.clone(), task.clone()));
        }
        for old in same.into_iter().filter(|old| !is_finished(old)) {
            let files = &task.locked_files;
            let named = same_words && !files.is_empty();
            let other_files = named && lacks_one_of(old, files);
            if other_files || other_text {
                again.changed.push(Change {
                    id: old.id.clone(),
                    files: other_files.then(|| files.clone()),
                    text: other_text.then(|| (task.description.clone(), task.spec_text.clone())),
                });
            }
            let mut more = old.locked_files.clone();
            more.retain(|file| !files.contains(file));
            if named && !other_files && !more.is_empty() {
                again.more.push((old.id.clone(), more));
            }
        }
    }
    let pairs = again.pairs.iter_mut().map(|(_, task)| task);
    for task in again.new.iter_mut().chain(pairs) {
        for id in &mut task.depends_on {
            if let Some(now) = ids.get(id) {
                *id = now.clone();
            }
        }
    }
    if same_words {
        // One pass has one brain. So a task that somebody worded anew is the default brain's when
        // another one of its pass still is as that brain made it.
        let passes: HashSet<u32> = existing
            .iter()
            .filter(|t| is_planned(t) && by_default_brain(t))
            .filter_map(|t| t.plan_version)
            .collect();
        for task in existing.iter().filter(|t| is_planned(t) && !is_finished(t)) {
            let Some(pass) = task.plan_version else {
                continue;
            };
            if asked.contains_key(&key_of(task, &asked)) {
                continue;
            }
            match passes.contains(&pass) {
                true => again.gone.push(task.id.clone()),
                false => again.unknown.push(task.id.clone()),
            }
        }
        for (id, task) in &again.pairs {
            let Some(old) = existing.iter().find(|t| t.id == *id) else {
                continue;
            };
            if !is_finished(old) && was_a_review(old, task) {
                again.other_kind.push(id.clone());
            }
            let done = old.status == TaskStatus::Completed;
            let list = match (&old.spec_text, &task.spec_text) {
                _ if old.title == WHOLE_SPEC => continue,
                (Some(old), now) if old.seen == seen(now.as_ref()) => continue,
                (Some(_), _) if done => &mut again.finished_text,
                (Some(_), _) => &mut again.other_text,
                (None, Some(_)) if done => continue,
                // One that the openai brain made has a text of its own.
                (None, Some(_)) if old.plan_version.is_some_and(|p| passes.contains(&p)) => {
                    &mut again.no_text
                }
                _ => continue,
            };
            list.push(id.clone());
        }
    }
    again
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brain::ForgeBrain;
    use crate::brain::rule_based::RuleBasedBrain;

    fn plan(spec: &str, start: u32) -> Vec<Task> {
        let mut tasks = RuleBasedBrain.decompose_plan(spec, &[], start).unwrap();
        tasks.iter_mut().for_each(|t| t.plan_version = Some(1));
        tasks
    }

    fn again(there: &[Task], spec: &str) -> Again {
        let next = there.len() as u32 + 1;
        compare(there, plan(spec, next), next, true)
    }

    fn ids(tasks: &[Task]) -> Vec<&str> {
        tasks.iter().map(|t| t.id.as_str()).collect()
    }

    fn changes(again: &Again) -> Vec<&str> {
        again.changed.iter().map(|c| c.id.as_str()).collect()
    }

    #[test]
    fn an_unchanged_spec_changes_nothing() {
        let spec = "# S\n## Login\nFiles: a.rs\n## Search\n## Search\n";
        let mut there = plan(spec, 1);
        there[1].status = TaskStatus::Completed;
        let result = again(&there, spec);
        assert!(result.new.is_empty() && result.changed.is_empty() && result.gone.is_empty());
        assert_eq!(result.known, 3);
        // Written code turns "Implement" into "Review existing": still the same heading.
        let with_code =
            format!("{spec}\n\n---\n\nEXISTING CODEBASE INVENTORY:\n\n- login.rs (3 lines)\n");
        let result = again(&there, &with_code);
        assert!(result.new.is_empty() && result.changed.is_empty());
    }

    /// Up to v1.11.0 one word in common with a file made a review of a heading, and a review writes nothing.
    #[test]
    fn a_review_that_an_older_forge_made_of_something_new_is_named_and_can_be_changed() {
        let spec = "## Tests for calc.py\nAll four.\n## Login\n## Fax\n## Print\n";
        let mut there = plan(spec, 1);
        for task in &mut there {
            task.description = format!("Review existing implementation of: {}", task.title);
            task.task_type = Some("review".into());
        }
        there[2].status = TaskStatus::Completed;
        there[3].description = "Look at the printer".into(); // by hand
        let files = "\n\n---\n\nEXISTING CODEBASE INVENTORY:\n\n- calc.py (3 lines)\n- login.py (3 lines)\n";
        let result = again(&there, &format!("{spec}{files}"));
        assert_eq!(result.other_kind, ["T-001"]);
        let now = &result.pairs[0].1;
        let gone = take_text(&mut there[0], now).unwrap();
        assert!(
            gone[0].contains("Review existing") && gone[0].contains("type test"),
            "{gone:?}"
        );
        assert_eq!(there[0].task_type.as_deref(), Some("test"));
        assert_eq!(there[0].description, "Implement: Tests for calc.py");
        assert!(take_text(&mut there[0], now).is_none(), "once is enough");
        assert!(
            again(&there, &format!("{spec}{files}"))
                .other_kind
                .is_empty()
        );
        // Written code makes a review of an open heading. That is no reason to stop writing.
        let mut open = plan("## Login\n", 1);
        let result = again(&open, &format!("## Login\n{files}"));
        assert_eq!(result.pairs[0].1.task_type.as_deref(), Some("review"));
        assert!(result.other_kind.is_empty());
        assert!(take_text(&mut open[0], &result.pairs[0].1).is_none_or(|gone| gone.is_empty()));
        assert_eq!(open[0].task_type.as_deref(), Some("implement"));
    }

    #[test]
    fn only_what_is_new_or_changed_comes() {
        let mut there = plan("## Login\nFiles: a.rs\n## Search\n## Old\n## Done\n", 1);
        there[3].status = TaskStatus::Completed;
        there[1].locked_files = vec!["by_hand.rs".into()];
        let spec = "## Login\nFiles: b.rs\n##  search\n## Done\nFiles: d.rs\n## Export\n";
        let result = again(&there, spec);
        assert_eq!(ids(&result.new), ["T-005"]);
        assert_eq!(result.new[0].title, "Export");
        assert_eq!(changes(&result), ["T-001"]);
        assert_eq!(result.changed[0].files, Some(vec!["b.rs".into()]));
        assert_eq!(result.changed[0].text, None);
        assert_eq!(result.gone, ["T-003"]);
    }

    #[test]
    fn a_task_may_name_more_files_than_the_spec() {
        let mut there = plan("## Login\nFiles: a.rs, b.rs\n## Search\n", 1);
        there[0].locked_files = ["b.rs", "by_hand.rs", "a.rs"].map(String::from).into();
        there[1].locked_files = vec!["by_hand.rs".into()];
        let result = again(&there, "## Login\nFiles: a.rs, b.rs\n## Search\n");
        assert!(result.changed.is_empty(), "{:?}", result.changed);
        let more = vec!["by_hand.rs".to_string()];
        assert_eq!(result.more, [("T-001".into(), more)]);

        let result = again(&there, "## Login\nFiles: a.rs, c.rs\n");
        assert_eq!(changes(&result), ["T-001"]);
        assert!(result.more.is_empty());
    }

    #[test]
    fn a_heading_that_comes_a_second_time_is_one_more_task() {
        let there = plan("## Search\nFiles: a.rs\n", 1);
        let result = again(&there, "## Search\nFiles: a.rs\n## Search\nFiles: b.rs\n");
        assert_eq!(ids(&result.new), ["T-002"]);
        assert_eq!(result.new[0].locked_files, ["b.rs"]);
        assert!(result.changed.is_empty());
    }

    #[test]
    fn tasks_an_older_forge_added_twice_all_get_their_files() {
        let mut there = plan("## Login\n", 1);
        there.extend(plan("## Login\n", 2));
        let result = again(&there, "## Login\nFiles: a.rs\n");
        assert!(result.new.is_empty());
        assert_eq!(changes(&result), ["T-001", "T-002"]);
    }

    #[test]
    fn checks_fixes_and_parts_of_a_task_are_no_plan() {
        let mut there = plan("## Login\n## Search\n", 1);
        there[0].phase = Some(TaskPhase::Fix);
        there[1].parent_task = Some("T-009".into());
        assert_eq!(again(&there, "## Login\n## Search\n").new.len(), 2);
        there[0].phase = Some(TaskPhase::Build);
        assert_eq!(ids(&again(&there, "## Login\n").new), [""; 0]);
    }

    #[test]
    fn a_spec_without_headings_is_compared_by_its_text() {
        for length in [20, 490, 700] {
            let spec = format!("Build a shop. {}", "x".repeat(length));
            let mut there = plan(&spec, 1);
            // As v1.9.0 wrote it: the list of files behind the text, cut at 500 characters.
            let old = format!("{spec}{AFTER_SPEC}\n\n- a.rs (1 lines)");
            there[0].description = old.chars().take(500).collect();
            let result = again(&there, &spec);
            assert!(
                result.new.is_empty() && result.changed.is_empty(),
                "{length}"
            );

            // Another list of source files is not another spec.
            let result = again(&there, &format!("{spec}{AFTER_SPEC}\n\n- b.rs (9 lines)"));
            assert!(
                result.new.is_empty() && result.changed.is_empty(),
                "{length}"
            );

            let result = again(&there, "Build a bakery.");
            assert_eq!(changes(&result), ["T-001"]);
            assert_eq!(
                result.changed[0].text,
                Some(("Build a bakery.".into(), None))
            );
            assert_eq!(result.changed[0].files, None);
            there[0].status = TaskStatus::Completed;
            assert_eq!(ids(&again(&there, "Build a bakery.").new), ["T-002"]);
        }
    }

    #[test]
    fn a_long_spec_without_headings_is_whole_in_its_task() {
        let long = format!("Build a shop. {}", "word ".repeat(200));
        let mut there = plan(&long, 1);
        assert!(
            there[0].description.len() == 500 && there[0].brief().contains(&long.trim_end()[600..])
        );
        assert!(again(&there, &long).changed.is_empty());
        // Another end is another spec, also where the description does not reach.
        let other = format!("{long}and more");
        let result = again(&there, &other);
        assert_eq!(changes(&result), ["T-001"]);
        let (_, whole) = result.changed[0].text.clone().unwrap();
        assert!(whole.unwrap().text.ends_with("and more"));
        assert!(result.other_text.is_empty() && result.no_text.is_empty());
        there[0].status = TaskStatus::Completed;
        assert_eq!(ids(&again(&there, &other).new), ["T-002"]);
        // A forge up to v1.10.0 cut it off.
        there[0].spec_text = None;
        assert!(again(&there, &long).new.is_empty());
        there[0].status = TaskStatus::Pending;
        assert_eq!(changes(&again(&there, &long)), ["T-001"]);
    }

    #[test]
    fn a_brain_that_words_freely_adds_other_titles_and_keeps_the_order() {
        let mut there = plan("## Login\n## Mine\n", 1);
        there[0].locked_files = vec!["a.rs".into()];
        let mut wanted = plan("## Login\nFiles: guess.rs\n## Export\n## Print\n", 3);
        wanted[1].depends_on = vec!["T-003".into()];
        wanted[2].depends_on = vec!["T-004".into(), "T-003".into()];
        let result = compare(&there, wanted, 3, false);
        assert_eq!(ids(&result.new), ["T-003", "T-004"]);
        assert_eq!(result.new[0].depends_on, ["T-001"]);
        assert_eq!(result.new[1].depends_on, ["T-003", "T-001"]);
        assert!(result.changed.is_empty() && result.gone.is_empty());
    }

    #[test]
    fn a_task_that_somebody_worded_anew_is_still_known() {
        let there = plan("## Login\n## Search\n", 1);
        for (title, description) in [
            ("Search", "My own words"),
            ("The search page", "Implement: Search"),
            (
                "The search page",
                "Review existing implementation of: Search",
            ),
        ] {
            let mut there = there.clone();
            there[1].title = title.into();
            there[1].description = description.into();
            let result = again(&there, "## Login\n## Search\nFiles: s.rs\n## Export\n");
            assert_eq!(ids(&result.new), ["T-003"], "{title}: {description}");
            assert_eq!(changes(&result), ["T-002"], "{title}: {description}");
            assert_eq!(result.changed[0].text, None);
            assert!(result.gone.is_empty() && result.unknown.is_empty());
        }
        // A title of its own that is a heading too says what the task is, not the old description.
        let mut there = there.clone();
        there[1].title = "Export".into();
        let result = again(&there, "## Login\n## Search\n## Export\n");
        assert_eq!(result.new[0].title, "Search");
        assert_eq!(result.new.len(), 1);
    }

    #[test]
    fn a_task_without_a_heading_is_told_by_the_others_of_its_pass() {
        let mut there = plan("## Login\n## Search\n", 1);
        there[1].description = "My own words".into();
        let result = again(&there, "## Login\n## Export\n");
        assert_eq!(ids(&result.new), ["T-003"]);
        assert_eq!(result.gone, ["T-002"]);
        assert!(result.unknown.is_empty());

        // Of another pass, so another brain can have made it.
        there[1].plan_version = Some(2);
        let result = again(&there, "## Login\n## Export\n");
        assert_eq!(result.unknown, ["T-002"]);
        assert!(result.gone.is_empty());

        // Finished, or never part of a plan: no question to anybody.
        there[1].status = TaskStatus::Completed;
        assert!(again(&there, "## Login\n").unknown.is_empty());
        there[1].status = TaskStatus::Pending;
        there[1].plan_version = None;
        assert!(again(&there, "## Login\n").unknown.is_empty());
    }
}
