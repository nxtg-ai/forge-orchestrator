use crate::core::file_name::stays_below;
use crate::core::state::StateManager;
use colored::Colorize;
use std::path::Path;

/// `forge task files <task> [files]`: names the files of a task that is there, or shows them.
pub fn files(project_root: &Path, task_id: &str, files: Vec<String>) -> anyhow::Result<()> {
    let forge_dir = project_root.join(".forge");
    if !forge_dir.exists() {
        anyhow::bail!("Forge is not initialized. Run `forge init` first.");
    }
    for file in &files {
        // `\\` separates folders too, wherever this project is opened.
        stays_below(&file.replace('\\', "/")).map_err(|_| {
            anyhow::anyhow!(
                "{file:?} is no file of this project. Name it as seen from the project's folder, such as \
                 src/a.rs"
            )
        })?;
    }
    let change = !files.is_empty();
    let task = StateManager::new(forge_dir).files_of(task_id, files)?;
    let names = match task.locked_files.is_empty() {
        true => "names no files".to_string(),
        false => format!("works on {}", task.locked_files.join(", ")),
    };
    let mark = if change { "✓".green() } else { "→".cyan() };
    println!("  {mark} {task_id} {names}");
    Ok(())
}
