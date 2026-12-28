use crate::brain::rule_based::file_names;
use crate::core::file_name::stays_below;
use crate::core::reserve::shown;
use crate::core::state::StateManager;
use colored::Colorize;
use std::path::Path;

/// `forge task files <task> [files]`: names the files of a task that is there, or shows them.
pub fn files(project_root: &Path, task_id: &str, files: Vec<String>) -> anyhow::Result<()> {
    let forge_dir = project_root.join(".forge");
    if !forge_dir.exists() {
        anyhow::bail!("Forge is not initialized. Run `forge init` first.");
    }
    let change = !files.is_empty();
    // The same rule as for the line `Files:` in a spec, so commas separate names here too.
    let files: Vec<String> = files
        .iter()
        .flat_map(|f| file_names(f))
        .map(String::from)
        .collect();
    anyhow::ensure!(
        !change || !files.is_empty(),
        "no file is named, so nothing changed"
    );
    for file in &files {
        // `\\` separates folders too, wherever this project is opened.
        stays_below(&file.replace('\\', "/")).map_err(|_| {
            anyhow::anyhow!(
                "{file:?} is no file of this project. Name it as seen from the project's folder, such as \
                 src/a.rs"
            )
        })?;
    }
    let task = StateManager::new(forge_dir).files_of(task_id, files)?;
    let names: Vec<String> = task.locked_files.iter().map(|file| shown(file)).collect();
    let names = match names.is_empty() {
        true => "names no files".to_string(),
        false => format!("works on {}", names.join(", ")),
    };
    let mark = if change { "✓".green() } else { "→".cyan() };
    println!("  {mark} {task_id} {names}");
    Ok(())
}
