//! The offer made when Sandbox is turned on for a project, or chosen for a session of one whose
//! default is off (the layout taken): Claude Code's
//! folder is bound into each sandboxed session's cage read-write, and only what's there at a
//! session's start is covered (`cage::config_layout`). An entry of the CLI's known layout that's
//! absent then could be made by the session, in the user's real folder, under Claude Code's own
//! rules alone. So taskman offers to make each one now, empty, for every start to cover; and it
//! records the links the folder holds, as the user's, which a start then follows. Nothing is made
//! without the user's yes, and nothing there is ever replaced or changed.

pub use super::cage::CREDENTIALS;
use super::cage::{READ_ONLY, WRITABLE};
use std::ffi::OsString;
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// What an entry the offer makes holds, when it's a file: each as the CLI reads an empty one.
const FILES: [(&str, &str); 4] = [
    ("settings.json", "{}\n"),
    ("keybindings.json", "{\"bindings\":[]}\n"),
    ("CLAUDE.md", ""),
    ("history.jsonl", ""),
];

/// The entry an IDE's extension makes, with its lock and token: hidden from sessions when it's
/// there.
const IDE: &str = "ide";

/// Every entry of the CLI's known layout, in the order the offer lists them: those it shows
/// read-only, those it gives the clone a copy of, and `ide/`.
pub fn known() -> Vec<&'static str> {
    READ_ONLY.iter().chain(WRITABLE.iter()).chain([&IDE]).copied().collect()
}

/// Whether the offer makes `name` as a file (`FILES`), and what it holds; None for a folder.
fn file(name: &str) -> Option<&'static str> {
    FILES.iter().find(|(n, _)| *n == name).map(|(_, text)| *text)
}

/// How an entry is named in the offer and the row: a folder with a slash after it.
pub fn shown(name: &str) -> String {
    if file(name).is_some() { name.to_string() } else { format!("{name}/") }
}

/// The known entries absent from Claude Code's folder `cfg`, in `known`'s order. A link counts as
/// there, whether or not it leads anywhere. Err when an entry can't be looked at.
pub fn absent(cfg: &Path) -> Result<Vec<&'static str>, String> {
    let mut out = Vec::new();
    for name in known() {
        let at = cfg.join(name);
        match std::fs::symlink_metadata(&at) {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => out.push(name),
            Err(e) => {
                return Err(format!("couldn't look at {}: {e}", crate::untrusted::path(&at)));
            }
        }
    }
    Ok(out)
}

/// The links Claude Code's folder `cfg` holds, each by its name and what it says, sorted.
pub fn links(cfg: &Path) -> Result<Vec<(OsString, PathBuf)>, String> {
    let listed = |e: io::Error| {
        format!("couldn't list Claude Code's folder, {}: {e}", crate::untrusted::path(cfg))
    };
    let mut out = Vec::new();
    for e in std::fs::read_dir(cfg).map_err(listed)? {
        let e = e.map_err(listed)?;
        if e.file_type().map_err(listed)?.is_symlink() {
            let said = std::fs::read_link(e.path()).map_err(listed)?;
            out.push((e.file_name(), said));
        }
    }
    out.sort();
    Ok(out)
}

/// Makes each of `names`, known entries, in Claude Code's folder `cfg`: a folder with `mkdir`, a
/// file with `O_EXCL`, holding what the CLI reads as empty. Neither replaces what's there, nor
/// follows a link there. Stops at the first that can't be made, naming it, with those made before
/// it left as they are: each is empty, and covered at the next start like the user's own.
pub fn make(cfg: &Path, names: &[&str]) -> Result<(), String> {
    for name in names {
        let at = cfg.join(name);
        // The user's own alone, as taskman's copies of them are: never wider than what the CLI
        // would have made in their place.
        let made = match file(name) {
            Some(text) => std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&at)
                .and_then(|mut f| io::Write::write_all(&mut f, text.as_bytes())),
            None => std::fs::DirBuilder::new().mode(0o700).create(&at),
        };
        made.map_err(|e| {
            let why = if e.kind() == io::ErrorKind::AlreadyExists {
                "something is there now, which taskman leaves as it is".to_string()
            } else {
                e.to_string()
            };
            format!("couldn't make {} ({why}); nothing else was made after it", {
                crate::untrusted::path(&at)
            })
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
