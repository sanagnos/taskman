//! The refs taskman keeps for a clone in the user's repository: its branch, and the record's
//! `set` and `import` (`Record::reference`). They're read and changed here only (spec S4):
//! - A ref that's symbolic is never changed, nor taken for the branch it names: a `b` that's an
//!   alias of main would otherwise have main moved or its alias deleted. It's refused, naming it.
//! - Every change is one `update-ref --no-deref --stdin` transaction, each ref at the value it was
//!   read at (or absent, for one made), so one changed meanwhile fails the whole of it.
//! - A ref that can't be read is an error, never taken for one that isn't there.

use super::make::{ran, said, user_git};
use crate::jail::Host;
use std::path::Path;
use std::time::{Duration, Instant};

/// One change in a transaction: each says the value the ref must have for it to apply.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op<'a> {
    /// Makes `name` at `new`; it mustn't be there.
    Create { name: &'a str, new: &'a str },
    /// Moves `name` from `old` to `new`.
    Update { name: &'a str, new: &'a str, old: &'a str },
    /// Deletes `name`, which must be at `old`.
    Delete { name: &'a str, old: &'a str },
}

impl Op<'_> {
    fn name(&self) -> &str {
        match self {
            Op::Create { name, .. } | Op::Update { name, .. } | Op::Delete { name, .. } => name,
        }
    }

    fn line(&self) -> String {
        match self {
            Op::Create { name, new } => format!("create {name} {new}\n"),
            Op::Update { name, new, old } => format!("update {name} {new} {old}\n"),
            Op::Delete { name, old } => format!("delete {name} {old}\n"),
        }
    }
}

/// Why refs weren't read: one is symbolic, which a caller keeps its hands off (a branch it would
/// have deleted is kept), or they couldn't be read, which is tried again.
#[derive(Debug, Clone, PartialEq)]
pub enum Unread {
    Symbolic(String),
    Failed(String),
}

impl From<Unread> for String {
    fn from(u: Unread) -> String {
        match u {
            Unread::Symbolic(why) | Unread::Failed(why) => why,
        }
    }
}

/// What the refs `names` hold in the repository at `repo`, in their order, by `until`: each the
/// object it names, or None when it isn't there. Err when one is symbolic, saying which and what
/// it names, or when they can't be read: git's answer is read in full or not at all.
pub fn read(
    host: &Host,
    repo: &Path,
    names: &[&str],
    until: Instant,
) -> Result<Vec<Option<String>>, Unread> {
    let left = until.saturating_duration_since(Instant::now());
    let mut cmd = user_git(host, repo).map_err(Unread::Failed)?;
    // A NUL between fields, as no ref's name holds one; a pattern matches the ref by that name
    // and those under it as a folder, which are skipped.
    cmd.args(["for-each-ref", "--format=%(refname)%00%(objectname)%00%(symref)", "--"]);
    cmd.args(names);
    let o = ran(&mut cmd, None, left).map_err(Unread::Failed)?;
    if !o.status.success() {
        return Err(Unread::Failed(format!("couldn't read {}: {}", names.join(", "), said(&o))));
    }
    let text = String::from_utf8_lossy(&o.stdout);
    let mut found = vec![None; names.len()];
    for line in text.lines() {
        let mut fields = line.split('\0');
        let (Some(name), Some(oid), Some(to)) = (fields.next(), fields.next(), fields.next())
        else {
            let said = crate::untrusted::line(line);
            return Err(Unread::Failed(format!(
                "couldn't read {}: git said {said}",
                names.join(", ")
            )));
        };
        let Some(at) = names.iter().position(|n| *n == name) else { continue };
        if !to.is_empty() {
            return Err(Unread::Symbolic(symbolic(name, to)));
        }
        found[at] = Some(oid.to_string());
    }
    // Neither a symbolic ref whose branch isn't there nor a broken one is listed above: each
    // asked for by name and not found is asked about again, which tells either from one that
    // isn't there.
    for (name, seen) in names.iter().zip(&found) {
        if seen.is_none()
            && let Some(to) = symbolic_target(host, repo, name, until).map_err(Unread::Failed)?
        {
            return Err(Unread::Symbolic(symbolic(name, &to)));
        }
    }
    Ok(found)
}

/// What the symbolic ref `name` names, if it's one: Ok(None) when it's a plain ref or isn't there.
fn symbolic_target(
    host: &Host,
    repo: &Path,
    name: &str,
    until: Instant,
) -> Result<Option<String>, String> {
    let mut cmd = user_git(host, repo)?;
    cmd.args(["symbolic-ref", "--quiet", "--", name]);
    let o = ran(&mut cmd, None, until.saturating_duration_since(Instant::now()))?;
    match o.status.code() {
        Some(0) => Ok(Some(String::from_utf8_lossy(&o.stdout).trim().to_string())),
        Some(1) => Ok(None),
        _ => Err(format!("couldn't read {name}: {}", said(&o))),
    }
}

fn symbolic(name: &str, to: &str) -> String {
    format!(
        "{name} is a symbolic ref, to {}, which taskman doesn't change or follow",
        crate::untrusted::line(to)
    )
}

/// Applies `ops` in the repository at `repo` as one transaction, by `until`: all or none. Each
/// ref is read first, and a symbolic one refuses the whole of it; git then checks each is still
/// at the value its op names, without following a symbolic ref made meanwhile.
pub fn change(host: &Host, repo: &Path, ops: &[Op], until: Instant) -> Result<(), String> {
    let names: Vec<&str> = ops.iter().map(Op::name).collect();
    read(host, repo, &names, until).map_err(String::from)?;
    let lines: String = ops.iter().map(Op::line).collect();
    let mut cmd = user_git(host, repo)?;
    cmd.args(["update-ref", "--no-deref", "--stdin"]);
    let left = until.saturating_duration_since(Instant::now());
    let o = ran(&mut cmd, Some(format!("start\n{lines}prepare\ncommit\n")), left)?;
    if o.status.success() { Ok(()) } else { Err(said(&o)) }
}

/// `Instant::now() + limit`, for callers that have a limit rather than an end.
pub fn by(limit: Duration) -> Instant {
    Instant::now() + limit
}

#[cfg(test)]
mod tests;
