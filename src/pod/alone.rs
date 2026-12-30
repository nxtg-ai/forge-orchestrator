//! Without an adoption: is there a cosmux on this computer that writes the list of pods too?
//!
//! cosmux asks nobody before it writes. So forge writes without an adoption only when nothing speaks for
//! one: no program, no tmux session that calls it, and no list that somebody else began. What cannot be
//! looked up counts as cosmux.

use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use super::adopt::{AtShim, HookOwner, at, classify_hook, shim_path};
use super::config::expand_path;
use super::error::Result;
use super::journal::journal_dir;
use super::state::state_path;
use super::tmux::{Existence, SessionHook, Tmux};

/// Where programs of a user stand, on PATH or not: a tmux hook or a script can call them by their place.
const PLACES: [&str; 5] = [
    "~/bin",
    "~/.local/bin",
    "~/.cargo/bin",
    "/usr/local/bin",
    "/opt/homebrew/bin",
];

/// What speaks for a cosmux here, in words for the user. `None`: forge is alone.
pub(super) fn cosmux() -> Option<String> {
    program().or_else(list).or_else(session)
}

fn program() -> Option<String> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs = std::env::split_paths(&path).chain(PLACES.map(expand_path));
    let mut places: Vec<PathBuf> = dirs.map(|dir| dir.join("cosmux")).collect();
    places.push(shim_path());
    let found = places.into_iter().find(|path| {
        let runs = std::fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0);
        runs && !matches!(at(path), Ok(AtShim::Ours | AtShim::LinkToOurs))
    })?;
    Some(format!("there is a cosmux at {}", found.display()))
}

fn list() -> Option<String> {
    let path = state_path();
    let there = match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return None,
        other => other.is_ok(),
    };
    let ours = std::fs::read_to_string(mark_path())
        .is_ok_and(|began| began.trim_end() == path.display().to_string());
    (!there || !ours).then(|| {
        format!(
            "forge did not begin the list {}, so a cosmux can have",
            path.display()
        )
    })
}

fn session() -> Option<String> {
    let unclear = |e: &dyn std::fmt::Display| {
        Some(format!(
            "tmux does not say whether a session calls cosmux ({e})"
        ))
    };
    let sessions = match Tmux::ask() {
        Ok(now) => now.sessions,
        Err(e) => return unclear(&e),
    };
    for name in sessions {
        for kind in SessionHook::ALL {
            match Tmux::show_hook(&name, kind) {
                Ok(hook) if classify_hook(hook.as_deref()) == HookOwner::Cosmux => {
                    return Some(format!("the tmux session '{name}' calls cosmux"));
                }
                Ok(_) => {}
                // It has ended in this moment.
                Err(_) if Tmux::session_existence(&name) == Existence::ConfirmedAbsent => break,
                Err(e) => return unclear(&e),
            }
        }
    }
    None
}

/// Says that forge began the list, and which one.
fn mark_path() -> PathBuf {
    journal_dir().join("pod-list.own")
}

/// Before the first write of a list that is not there yet, with or without an adoption: after an
/// `unadopt` it is still a list that forge began.
pub(super) fn mark_a_new_list() -> Result<()> {
    let path = state_path();
    if std::fs::symlink_metadata(&path).is_ok() {
        return Ok(());
    }
    let mark = mark_path();
    super::adopt::assert_shim_write_allowed_journal(&mark);
    std::fs::create_dir_all(journal_dir())?;
    crate::core::whole_file::write_atomic(&mark, format!("{}\n", path.display()).as_bytes())?;
    Ok(())
}
