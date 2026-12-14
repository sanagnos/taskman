//! Bringing a sandboxed session's work into the user's repository: its branch fetched from the
//! clone (`fetch`), through `git-upload-pack` in taskman's jail, into the record's `import` ref,
//! and the user's branch following it (`follow`) when it's still where taskman last set it. At
//! each turn's end (the sandboxed session's hook), when the user asks (a refresh), and before the
//! ticket's clone is removed. Every git here is a host command on the user's repository
//! (`make::user_git`); none runs in the clone, which only the jail reads.

use super::make::{checked_out_by, origin_default, ran, said, user_git};
use super::{Found, Record};
use crate::jail::{self, GitDir, Host};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long a fetch the user asked for, or the one before removal, may take.
pub const FETCH_LIMIT: Duration = Duration::from_secs(120);

/// How much a ticket's fetches may bring in all, but the one before its clone is removed, which
/// mustn't be held back or the work could never come across; and how much a clone's objects may
/// take when they're measured, as a multiple of the user's own repository's past that.
const MAX_OBJECTS: u64 = if cfg!(test) { 1 << 20 } else { 2 << 30 };
const MAX_TIMES_OWN: u64 = 10;

/// What git is told the clone's path is: its jail serves the clone whatever path it's given
/// (`jail::upload_pack`), so this is only for git to have one.
const CLONE_URL: &str = "/taskman/clone";

/// The start of a quarantine folder's name, in the user's repository's `objects`, then the
/// record's id and a random part: what one fetch brings, before it's moved in (`fetch`).
const INCOMING: &str = "taskman-incoming-";

/// The settings every git on the user's repository here runs with. Nothing fetched from anywhere
/// the clone's configuration names: only the local protocol the clone is read by, no bundle or
/// packfile URIs; protocol v2, which serves a commit asked for by its id. And no automatic gc,
/// maintenance or commit-graph: each fetch adds a pack, and a repack of the whole repository
/// would run inside the fetch, past a turn's end's time, while the objects aren't in yet.
const QUIET: [&str; 18] = [
    "-c",
    "protocol.allow=never",
    "-c",
    "protocol.file.allow=always",
    "-c",
    "transfer.bundleURI=false",
    "-c",
    "fetch.uriProtocols=",
    "-c",
    "protocol.version=2",
    "-c",
    "gc.auto=0",
    "-c",
    "maintenance.auto=false",
    "-c",
    "fetch.writeCommitGraph=false",
    "-c",
    "core.hooksPath=/dev/null",
];

/// Why a fetch is made, which decides what it may take the time to do.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Why {
    /// At a turn's end, in the hook's little time: the clone's objects aren't measured first, and
    /// the fetches so far count against `MAX_OBJECTS`.
    Turn,
    /// Asked for (a refresh): the clone's objects measured too.
    Asked,
    /// Before the clone is removed, once its session has stopped: measured, and not held back by
    /// what earlier fetches brought.
    Closing,
}

/// What a fetch brought: the commit the clone's branch was at, now at the record's `import` ref,
/// and why the user's branch didn't follow it, if it didn't (`follow`).
#[derive(Debug, PartialEq)]
pub struct Fetched {
    pub commit: String,
    pub kept: Option<String>,
}

/// Fetches `record`'s branch from its clone into its project's repository, within `limit` (each
/// git call gets what's left): the commit it's at, asked of the clone first (`ls-remote`), then
/// fetched by its id into a quarantine folder of the repository's objects, with no ref naming it,
/// its objects checked as they come (`fsckObjects`); measured there, and moved in only once under
/// the limit, then the record's `import` ref set to it and the branch following (`follow`). No
/// tag comes across, and nothing is checked out anywhere. The clone is read only by
/// `git-upload-pack` in taskman's jail, which shows it the clone's `.git` alone, bound by a
/// descriptor opened without following a link: a link or an `alternates` the session put there
/// leads only where it could read anyway. One fetch of a clone at a time (`Lock`), so a turn's end
/// and a refresh don't race. Err says why nothing came across.
pub fn fetch(host: &Host, record: &Record, why: Why, limit: Duration) -> Result<Fetched, String> {
    let until = Instant::now() + limit;
    let left = || until.saturating_duration_since(Instant::now());
    let repo = &record.owner.repo;
    let _lock = Lock::take(host, &record.id, until)?;
    let git_dir = clone_git_dir(record)?;
    if let Some(missing) = jail::missing_within(host, left()) {
        return Err(format!("taskman's jail doesn't run ({missing}), so its branch isn't fetched"));
    }
    let counted = host.state.join("clones").join(format!("{}.bytes", record.id));
    let so_far = std::fs::read_to_string(&counted)
        .ok()
        .and_then(|t| t.trim().parse::<u64>().ok())
        .unwrap_or(0);
    if why != Why::Closing && so_far > MAX_OBJECTS {
        return Err(format!(
            "its fetches have brought {} MiB, over the {} MiB taskman fetches for a ticket; \
             closing it fetches it once more",
            so_far >> 20,
            MAX_OBJECTS >> 20
        ));
    }
    let folders = crate::git::project_folders(repo).map_err(|e| e.to_string())?;
    let objects = folders.common.join("objects");
    if why != Why::Turn {
        let theirs = objects_in_clone(host, &git_dir, left())?;
        let mut own = user_git(host, repo)?;
        own.args(["count-objects", "-v"]);
        let own = ran(&mut own, None, left()).ok().and_then(|o| count(&o.stdout)).unwrap_or(0);
        let most = MAX_OBJECTS.max(own.saturating_mul(MAX_TIMES_OWN));
        if theirs > most {
            return Err(format!(
                "its clone's objects take {} MiB, over the {} MiB taskman fetches",
                theirs >> 20,
                most >> 20
            ));
        }
    }
    let wanted = format!("refs/heads/{}", record.branch);
    let serving = jail::upload_pack(host, &git_dir)?;
    let (ask, branch) = (user_git(host, repo)?, &wanted);
    let listed = serving
        .run(left(), move |words| {
            let mut cmd = ask;
            cmd.args(QUIET).arg("ls-remote").arg(upload_pack_arg(words)).arg(CLONE_URL);
            cmd.arg(branch);
            cmd
        })
        .map_err(|e| failed("ls-remote", &e))?;
    if !listed.status.success() {
        return Err(format!("git ls-remote failed: {}", said(&listed)));
    }
    let commit = String::from_utf8_lossy(&listed.stdout)
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .find(|(_, name)| *name == wanted)
        .map(|(id, _)| id.to_string())
        .filter(|id| matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| format!("its clone has no branch {}", record.branch))?;
    let incoming = objects.join(format!("{INCOMING}{}-{}", record.id, random()?));
    let brought = (|| {
        std::fs::create_dir_all(incoming.join("pack"))
            .map_err(|e| format!("couldn't make a folder for the fetch: {e}"))?;
        let serving = jail::upload_pack(host, &git_dir)?;
        let mut cmd = user_git(host, repo)?;
        let (into, home, wanted) = (&incoming, &objects, &commit);
        let got = serving
            .run(left(), move |words| {
                // Checked as each object comes. Both unpack limits, as `fetch.unpackLimit`
                // overrides `transfer.unpackLimit`, so what comes is one pack to measure.
                cmd.args(QUIET).args(["-c", "fetch.fsckObjects=true"]);
                cmd.args(["-c", "transfer.fsckObjects=true"]);
                cmd.args(["-c", "transfer.unpackLimit=1", "-c", "fetch.unpackLimit=1"]);
                cmd.args(["fetch", "--quiet", "--no-tags", "--no-recurse-submodules"]);
                cmd.arg("--no-write-fetch-head").arg(upload_pack_arg(words)).arg(CLONE_URL);
                cmd.arg(wanted);
                cmd.env("GIT_OBJECT_DIRECTORY", into);
                cmd.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", home);
                cmd.env("GIT_NO_REPLACE_OBJECTS", "1");
                cmd
            })
            .map_err(|e| failed("fetch", &e))?;
        if !got.status.success() {
            return Err(format!("git fetch failed: {}", said(&got)));
        }
        let brought = size(&incoming);
        if why != Why::Closing && so_far.saturating_add(brought) > MAX_OBJECTS {
            return Err(format!(
                "the fetch would bring {} MiB, past the {} MiB taskman fetches for a ticket; \
                 closing it fetches it once more",
                brought >> 20,
                MAX_OBJECTS >> 20
            ));
        }
        move_in(&incoming, &objects)?;
        Ok(brought)
    })();
    let _ = std::fs::remove_dir_all(&incoming);
    let brought = brought?;
    // Its own time, not what's left: once the objects are in, the ref is what keeps them from
    // git's clean-up.
    let import = record.reference("import");
    let mut set = user_git(host, repo)?;
    set.args(["update-ref", &import, &commit]);
    let o = ran(&mut set, None, Duration::from_secs(5))?;
    if !o.status.success() {
        return Err(format!("couldn't set {import}: {}", said(&o)));
    }
    if brought > 0 {
        let _ = std::fs::create_dir_all(counted.parent().unwrap_or(Path::new(".")));
        let _ = std::fs::write(&counted, so_far.saturating_add(brought).to_string());
    }
    let kept = follow(host, record, &commit, until);
    Ok(Fetched { commit, kept })
}

/// The record's clone's `.git`, opened for the jail (`GitDir`), once its folder is seen to be the
/// record's own (`observe`) and the one opened is that folder.
fn clone_git_dir(record: &Record) -> Result<GitDir, String> {
    let shown = crate::untrusted::path(&record.path);
    match super::observe(record).at_path {
        Found::Ours { sealed: false, token } if token || super::has_birth(record) => {}
        Found::Ours { sealed: true, .. } => {
            return Err(format!("its clone at {shown} is closed off, so its branch isn't fetched"));
        }
        Found::Absent => return Err(format!("its clone at {shown} is gone")),
        Found::Unknown(why) => return Err(why),
        _ => return Err(super::not_ours(record, false)),
    }
    let git_dir = GitDir::open(&record.real).map_err(|e| {
        format!("its clone's .git can't be read ({e}), so its branch isn't fetched")
    })?;
    if record.identity.is_none_or(|id| id.ino != git_dir.root.1) {
        return Err(format!("the folder at {shown} changed as it was opened; try again"));
    }
    Ok(git_dir)
}

/// git's `--upload-pack` with the jail's words.
fn upload_pack_arg(words: &std::ffi::OsStr) -> std::ffi::OsString {
    let mut arg = std::ffi::OsString::from("--upload-pack=");
    arg.push(words);
    arg
}

/// What a git call that couldn't run says.
fn failed(what: &str, e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::TimedOut => format!("git {what} took too long"),
        _ => format!("could not run git {what}: {e}"),
    }
}

/// 16 random hex digits, for a quarantine folder's name.
fn random() -> Result<String, String> {
    crate::util::random_hex().map_err(|e| format!("couldn't name a folder for the fetch: {e}"))
}

/// How many bytes the clone's objects take, as git counts them in the jail (`count`).
fn objects_in_clone(host: &Host, git_dir: &GitDir, limit: Duration) -> Result<u64, String> {
    let o = jail::git_in_clone(host, git_dir, &["count-objects", "-v"], limit)
        .map_err(|e| failed("count-objects", &e))?;
    match o.status.success().then(|| count(&o.stdout)).flatten() {
        Some(n) => Ok(n),
        None => {
            Err("taskman couldn't measure its clone's objects, so its branch isn't fetched".into())
        }
    }
}

/// The bytes `git count-objects -v` says the objects take: loose, packed and garbage, which it
/// gives in KiB. None when it doesn't say.
fn count(out: &[u8]) -> Option<u64> {
    let text = String::from_utf8_lossy(out);
    let mut total = 0u64;
    let mut seen = false;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        if matches!(key.trim(), "size" | "size-pack" | "size-garbage") {
            total = total.saturating_add(value.trim().parse::<u64>().ok()?.saturating_mul(1024));
            seen = true;
        }
    }
    seen.then_some(total)
}

/// Bytes in the files under `dir`, a folder taskman made, links not followed.
fn size(dir: &Path) -> u64 {
    let mut total = 0u64;
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let Ok(m) = std::fs::symlink_metadata(e.path()) else { continue };
            if m.is_dir() {
                todo.push(e.path());
            } else {
                total = total.saturating_add(m.len());
            }
        }
    }
    total
}

/// Moves what a fetch brought into `incoming` among the repository's objects at `objects`: each
/// pack's index last, so git never sees a pack before it's whole, and loose objects as they are.
/// One already there is left, as its name is its content.
fn move_in(incoming: &Path, objects: &Path) -> Result<(), String> {
    let into = |from: &Path, to: &Path| -> Result<(), String> {
        if std::fs::symlink_metadata(to).is_ok() {
            return Ok(());
        }
        std::fs::rename(from, to).map_err(|e| format!("couldn't move the fetched objects in: {e}"))
    };
    let mut packs: Vec<PathBuf> = std::fs::read_dir(incoming.join("pack"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| ["pack", "rev", "idx"].iter().any(|k| x == *k)))
        .collect();
    packs.sort_by_key(|p| p.extension().is_some_and(|x| x == "idx"));
    for p in packs {
        into(&p, &objects.join("pack").join(p.file_name().unwrap_or_default()))?;
    }
    for d in std::fs::read_dir(incoming).into_iter().flatten().flatten() {
        let name = d.file_name().to_string_lossy().to_string();
        if name.len() != 2 || !name.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let _ = std::fs::create_dir_all(objects.join(&name));
        for f in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
            into(&f.path(), &objects.join(&name).join(f.file_name()))?;
        }
    }
    Ok(())
}

/// Moves `record`'s branch to `commit`, with its `set` ref, in one transaction, by `until`, when
/// it may (docs/design.md): taskman made it (its `set` ref is there), it's where taskman last set
/// it, it isn't the default branch, as saved or as origin's `HEAD` says now (one that can't be
/// read counts as it), and no checkout uses it (`make::checked_out`). Why it didn't, when it
/// didn't: the commits are at the record's `import` ref all the same. One already at `commit` is
/// left, its `set` ref moved there too when taskman made it, so a branch the user moved onto the
/// session's commit is followed on.
pub fn follow(host: &Host, record: &Record, commit: &str, until: Instant) -> Option<String> {
    let left = || until.saturating_duration_since(Instant::now());
    let repo = &record.owner.repo;
    let b = &record.branch;
    let heads = format!("refs/heads/{b}");
    let set = record.reference("set");
    let import = record.reference("import");
    let kept = |why: &str| Some(format!("its commits are at {import}, as {b} {why}"));
    let rev = |name: &str| -> Result<Option<String>, String> {
        let mut cmd = user_git(host, repo)?;
        cmd.args(["rev-parse", "--verify", "--quiet", &format!("{name}^{{commit}}")]);
        let o = ran(&mut cmd, None, left())?;
        Ok(o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string()))
    };
    let (now, last) = match (rev(&heads), rev(&set)) {
        (Ok(now), Ok(last)) => (now, last),
        (Err(why), _) | (_, Err(why)) => return kept(&format!("couldn't be read ({why})")),
    };
    let transaction = |lines: &str| -> Result<(), String> {
        let mut cmd = user_git(host, repo)?;
        cmd.args(["update-ref", "--stdin"]);
        let o = ran(&mut cmd, Some(format!("start\n{lines}prepare\ncommit\n")), left())?;
        if o.status.success() { Ok(()) } else { Err(said(&o)) }
    };
    if now.as_deref() == Some(commit) {
        if let Some(last) = last.filter(|l| l != commit) {
            let _ = transaction(&format!("update {set} {commit} {last}\n"));
        }
        return None;
    }
    let Some(last) = last else { return kept("isn't a branch taskman made for this ticket") };
    let Some(now) = now else { return kept("was deleted since taskman made it") };
    if now != last {
        return kept("moved since taskman last set it");
    }
    if *b == record.default {
        return kept("is the default branch");
    }
    match origin_default(host, repo, left()) {
        Ok(Some(d)) if d == *b => return kept("is origin's default branch"),
        Ok(_) => {}
        Err(why) => return kept(&format!("may be the default branch: {why}")),
    }
    if let Some(why) = checked_out_by(repo, b, left()) {
        return kept(&format!("isn't moved: {why}"));
    }
    match transaction(&format!("update {heads} {commit} {now}\nupdate {set} {commit} {now}\n")) {
        Ok(()) => None,
        Err(why) => kept(&format!("couldn't be moved ({why}); it's tried again at the next fetch")),
    }
}

/// Clears what fetches stopped part-way left in the repository at `repo`: their quarantine
/// folders, each only while no fetch holds its record's lock, so none is cleared under a fetch.
/// What's in one no ref names. At taskman's start, on a worker.
pub fn sweep(host: &Host, repo: &Path) {
    let Ok(folders) = crate::git::project_folders(repo) else { return };
    let objects = folders.common.join("objects");
    for e in std::fs::read_dir(&objects).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Some(rest) = name.strip_prefix(INCOMING) else { continue };
        let Some((id, _)) = rest.split_once('-') else { continue };
        if !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        // Held while it's deleted, so no fetch starts into it meanwhile.
        if let Some(_held) = Lock::try_take(host, id) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// One fetch of a clone at a time, across taskman and its hooks: a file lock in taskman's state,
/// by the record's id. Held while the file is open.
struct Lock {
    _file: std::fs::File,
}

impl Lock {
    fn open(host: &Host, id: &str) -> std::io::Result<std::fs::File> {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(std::io::Error::other("not a record's id"));
        }
        let dir = host.state.join("clones");
        std::fs::create_dir_all(&dir)?;
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(format!("{id}.lock")))
    }

    fn try_lock(file: &std::fs::File) -> bool {
        // SAFETY: flock on a descriptor the caller owns; it reads or writes no memory.
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
    }

    /// The lock on record `id`'s fetches, if no one holds it now.
    fn try_take(host: &Host, id: &str) -> Option<Lock> {
        let file = Self::open(host, id).ok()?;
        Self::try_lock(&file).then_some(Lock { _file: file })
    }

    /// The lock on record `id`'s fetches, waited for until `until`.
    fn take(host: &Host, id: &str, until: Instant) -> Result<Lock, String> {
        let file = Self::open(host, id).map_err(|e| format!("couldn't lock its fetches: {e}"))?;
        loop {
            if Self::try_lock(&file) {
                return Ok(Lock { _file: file });
            }
            if Instant::now() >= until {
                return Err("another fetch of its branch is running; it fetches again later".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::clone::make::tests::{git, setup};
    use crate::clone::{At, Stage, folder, make};

    /// A user's repository with a finished clone of it on `eng-52`, made as taskman makes one,
    /// and a commit of the session's in the clone: a host with a jail, the repository and the
    /// record. None, the test skipped, without a jail (`jail::require`).
    pub(crate) fn ready(name: &str) -> Option<(Host, PathBuf, Record, String)> {
        let host = jail::require()?;
        let (_, repo, mut r) = setup(&format!("fetch-{name}"));
        make::branch(&host, &repo, &r, false).unwrap();
        r.identity = Some(folder::make(&r).unwrap());
        make::repository(&host, &repo, &r).unwrap();
        r.stage = Stage::Ready;
        let work = commit_in(&host, &r.path, "the session's work");
        Some((host, repo, r, work))
    }

    /// A commit in `dir` with message `m`, as the session would make one.
    fn commit_in(host: &Host, dir: &Path, m: &str) -> String {
        git(host, dir, &["commit", "-q", "--allow-empty", "-m", m]);
        git(host, dir, &["rev-parse", "HEAD"])
    }

    pub(crate) fn rev(host: &Host, repo: &Path, name: &str) -> Option<String> {
        let mut cmd = host.own_git();
        cmd.arg("-C").arg(repo).args(["rev-parse", "--verify", "--quiet", name]);
        let o = crate::proc::run(&mut cmd, Duration::from_secs(10)).unwrap();
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
    }

    fn quarantines(repo: &Path) -> Vec<String> {
        std::fs::read_dir(repo.join(".git/objects"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(INCOMING))
            .collect()
    }

    /// The session's commit comes across to the record's `import` ref, and the branch taskman
    /// made follows it with its `set` ref; a fetch with nothing new changes nothing.
    #[test]
    fn the_sessions_commits_come_across_and_the_branch_follows() {
        let Some((host, repo, r, work)) = ready("follows") else { return };
        let got = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap();
        assert_eq!(got, Fetched { commit: work.clone(), kept: None });
        assert_eq!(rev(&host, &repo, &r.reference("import")).as_ref(), Some(&work));
        assert_eq!(rev(&host, &repo, "refs/heads/eng-52").as_ref(), Some(&work));
        assert_eq!(rev(&host, &repo, &r.reference("set")).as_ref(), Some(&work));
        assert_eq!(rev(&host, &repo, "refs/heads/main"), r.start, "the default branch stays");
        assert!(quarantines(&repo).is_empty());
        let again = fetch(&host, &r, Why::Turn, FETCH_LIMIT).unwrap();
        assert_eq!(again, Fetched { commit: work, kept: None });
    }

    /// The branch stays where the user left it, and says why, when it isn't taskman's to move:
    /// moved since, checked out, or the default branch. The commits are at `import` each time.
    #[test]
    fn the_branch_stays_when_it_isnt_taskmans_to_move() {
        let Some((host, repo, mut r, work)) = ready("stays") else { return };
        let start = r.start.clone().unwrap();
        // The user committed on it.
        git(&host, &repo, &["checkout", "-q", "eng-52"]);
        let theirs = commit_in(&host, &repo, "the user's");
        let got = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap();
        assert_eq!(got.commit, work);
        let kept = got.kept.unwrap();
        assert!(kept.contains("moved since") && kept.contains(&r.reference("import")), "{kept}");
        assert_eq!(rev(&host, &repo, "refs/heads/eng-52"), Some(theirs));
        // Back where taskman set it, but checked out in the main checkout.
        git(&host, &repo, &["reset", "-q", "--hard", &start]);
        let kept = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap().kept.unwrap();
        assert!(kept.contains("checked out in the main checkout"), "{kept}");
        assert_eq!(rev(&host, &repo, "refs/heads/eng-52").as_ref(), Some(&start));
        git(&host, &repo, &["checkout", "-q", "main"]);
        // The default branch, as saved.
        r.default = "eng-52".into();
        let kept = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap().kept.unwrap();
        assert!(kept.contains("is the default branch"), "{kept}");
        r.default = "main".into();
        // And followed once it may be.
        assert_eq!(fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap().kept, None);
        assert_eq!(rev(&host, &repo, "refs/heads/eng-52"), Some(work));
        // A branch taskman didn't make is never moved.
        let mut user_s = r.clone();
        user_s.id = "fedcba9876543210".into();
        let kept = fetch(&host, &user_s, Why::Asked, FETCH_LIMIT).unwrap().kept;
        assert!(kept.is_none_or(|k| k.contains("isn't a branch taskman made")));
    }

    /// The clone's git folder can't lead the fetch into another repository: an `alternates` naming
    /// another repository's objects, with the clone's branch on a commit only those hold, brings
    /// nothing, as the jail shows the clone's `.git` alone. Without the jail the same fetch gets
    /// it.
    #[test]
    fn a_clone_pointing_at_another_repositorys_objects_gets_nothing_of_theirs() {
        let Some((host, repo, r, _)) = ready("alternates") else { return };
        let other = repo.with_file_name("other");
        std::fs::create_dir_all(&other).unwrap();
        git(&host, &other, &["init", "-q", "-b", "main"]);
        let secret = commit_in(&host, &other, "only the other repository's");
        let info = r.path.join(".git/objects/info");
        std::fs::create_dir_all(&info).unwrap();
        let theirs = other.join(".git/objects");
        std::fs::write(info.join("alternates"), format!("{}\n", theirs.display())).unwrap();
        git(&host, &r.path, &["update-ref", "refs/heads/eng-52", &secret]);
        let why = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap_err();
        assert!(why.contains("failed"), "{why}");
        assert_eq!(rev(&host, &repo, &r.reference("import")), None);
        assert_eq!(rev(&host, &repo, &format!("{secret}^{{commit}}")), None, "it came across");
        assert!(quarantines(&repo).is_empty(), "what it brought is cleared");
        // The control: git's own upload-pack, outside the jail, follows the alternates.
        let mut cmd = host.own_git();
        cmd.arg("-C").arg(&repo).args(["fetch", "-q", "--no-tags"]).arg(&r.path);
        cmd.arg("refs/heads/eng-52:refs/control");
        assert!(crate::proc::run(&mut cmd, Duration::from_secs(20)).unwrap().status.success());
        assert_eq!(rev(&host, &repo, "refs/control"), Some(secret));
    }

    /// A folder at the clone's path that isn't the record's is never read.
    #[test]
    fn a_folder_that_isnt_the_clone_is_not_fetched() {
        let Some((host, repo, r, _)) = ready("replaced") else { return };
        std::fs::rename(&r.path, r.path.with_extension("moved")).unwrap();
        std::fs::create_dir_all(r.path.join(".git")).unwrap();
        let why = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap_err();
        assert!(why.contains("can't tell is its own"), "{why}");
        std::fs::remove_dir_all(&r.path).unwrap();
        let why = fetch(&host, &r, Why::Asked, FETCH_LIMIT).unwrap_err();
        assert!(why.contains("is gone"), "{why}");
        assert_eq!(rev(&host, &repo, &r.reference("import")), None);
    }

    /// What a fetch brings is held to `MAX_OBJECTS`, with the fetches so far counted, but for the
    /// one before removal; what's refused is cleared. What the clone takes is measured when there's
    /// time, before removal too, so a clone too big to fetch is kept.
    #[test]
    fn a_fetch_is_held_to_its_size_but_the_last() {
        let Some((host, repo, r, _)) = ready("size") else { return };
        // Random, so it doesn't compress below the limit.
        let mut noise = vec![0u8; usize::try_from(MAX_OBJECTS + (64 << 10)).unwrap()];
        use std::io::Read;
        std::fs::File::open("/dev/urandom").unwrap().read_exact(&mut noise).unwrap();
        std::fs::write(r.path.join("big"), noise).unwrap();
        git(&host, &r.path, &["add", "big"]);
        let work = commit_in(&host, &r.path, "big");
        let why = fetch(&host, &r, Why::Turn, FETCH_LIMIT).unwrap_err();
        assert!(why.contains("would bring"), "{why}");
        assert!(quarantines(&repo).is_empty());
        assert_eq!(rev(&host, &repo, &r.reference("import")), None);
        for why in [Why::Asked, Why::Closing] {
            let said = fetch(&host, &r, why, FETCH_LIMIT).unwrap_err();
            assert!(said.contains("clone's objects take"), "{why:?}: {said}");
        }
        // A small clone after fetches that brought much: only the last fetch takes it.
        git(&host, &r.path, &["reset", "-q", "--hard", "HEAD~"]);
        git(&host, &r.path, &["reflog", "expire", "--expire=now", "--all"]);
        git(&host, &r.path, &["gc", "-q", "--prune=now"]);
        let small = commit_in(&host, &r.path, "small");
        let counted = host.state.join("clones").join(format!("{}.bytes", r.id));
        std::fs::create_dir_all(counted.parent().unwrap()).unwrap();
        std::fs::write(&counted, (MAX_OBJECTS + 1).to_string()).unwrap();
        let said = fetch(&host, &r, Why::Turn, FETCH_LIMIT).unwrap_err();
        assert!(said.contains("fetches have brought"), "{said}");
        assert_eq!(fetch(&host, &r, Why::Closing, FETCH_LIMIT).unwrap().commit, small);
        assert_ne!(small, work);
    }

    /// One fetch of a clone at a time, and the sweep clears only quarantines no fetch holds.
    #[test]
    fn fetches_of_a_clone_take_turns_and_the_sweep_leaves_a_running_ones() {
        let Some((host, repo, r, _)) = ready("lock") else { return };
        let held = Lock::take(&host, &r.id, Instant::now()).unwrap();
        let why = fetch(&host, &r, Why::Turn, Duration::from_millis(200)).unwrap_err();
        assert!(why.contains("another fetch"), "{why}");
        let left = repo.join(".git/objects").join(format!("{INCOMING}{}-0123", r.id));
        std::fs::create_dir_all(left.join("pack")).unwrap();
        sweep(&host, &repo);
        assert!(left.is_dir(), "swept under a running fetch");
        drop(held);
        // Let go, the lock can still be held a moment: a process another thread forks holds a
        // copy of each descriptor until its exec closes them, and other tests run git meanwhile.
        let until = Instant::now() + Duration::from_secs(10);
        while left.exists() && Instant::now() < until {
            sweep(&host, &repo);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!left.exists());
        assert!(Lock::take(&host, "../x", Instant::now()).is_err(), "not a record's id");
        assert!(folder::delete(&r, At::Path, true).is_ok());
    }

    #[test]
    fn counts_what_git_says_the_objects_take() {
        let out = b"count: 3\nsize: 12\nin-pack: 9\npacks: 1\nsize-pack: 20\nprune-packable: 0\n\
                    garbage: 0\nsize-garbage: 1\n";
        assert_eq!(count(out), Some(33 * 1024));
        assert_eq!(count(b"nothing\n"), None);
        assert_eq!(count(b"size: lots\n"), None);
    }
}
