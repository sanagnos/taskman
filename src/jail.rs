//! What taskman runs on a sandboxed session's clone runs in a jail of its own: bubblewrap, with
//! an empty root that holds only what git needs to run (the system's programs and libraries, read
//! only), and the clone's `.git`, bound by a descriptor taskman opened and checked. The clone's
//! `.git` is the session's to write, so anything that reads it can be pointed elsewhere: a link in
//! `refs/heads` or `objects/` names another repository's refs and objects, and taskman's fetch
//! would serve them. In the jail there's nothing else to lead to: no home folder, no `/tmp` or
//! `/run`, no drives, no sockets. So `upload-pack` serves the fetch from in here, and the clone's
//! refs are read from in here; the receiving `git fetch` in the user's repository reads only the
//! pack it's sent. The jail has no network, no further user namespaces and no sockets (a seccomp
//! filter), as the clone's own configuration may run a program in it.
//!
//! Everything taskman starts for a sandboxed session, in the jail or not, runs git and bubblewrap
//! by the absolute paths it was given (`Programs`), with a cleared environment, the home folder
//! from the system's user list and taskman's state folder as its working folder (`Host`), all
//! fixed when the session starts: never from the environment of a hook, which a project's settings
//! can set.
//!
//! Linux only. A sandboxed session needs a working jail, as it needs bubblewrap (`missing`): on
//! macOS, whose sandbox is Seatbelt, none starts yet.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The folders every host command's `PATH` ends with, after those of git and bubblewrap.
const SYSTEM_PATH: [&str; 3] = ["/usr/local/bin", "/usr/bin", "/bin"];

/// The system folders the jail shows, read-only, when they're there: each a folder bound as it
/// is, with whatever is mounted under it, or a link (a merged `/usr`'s `/bin`) made again as the
/// same link.
pub(crate) const SYSTEM: [&str; 7] =
    ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/lib32", "/libx32"];

/// Where else a git the jail runs may be installed, with its libraries (`git_files`): nowhere but
/// the system's folders and these (a git from Nix on another distribution). Not the home folder,
/// so not Linuxbrew's git either. NixOS itself isn't supported: the jail needs `/bin/sh`, `grep`,
/// `sed`, `readlink` and `unshare` in the system's folders.
const OTHER_ROOTS: [&str; 2] = ["/opt", "/nix/store"];

/// The files of `/etc` the loader reads to find libraries.
const LOADER: [&str; 3] = ["/etc/ld.so.cache", "/etc/ld.so.conf", "/etc/ld.so.conf.d"];

/// Where a clone's `.git` is in the jail.
pub const GIT_DIR: &str = "/clone.git";

/// The configuration every git in the jail gets over the clone's own (`GIT_CONFIG_COUNT`, which
/// outranks configuration files): nothing that runs a program, no hooks, no pager.
const PINS: [(&str, &str); 8] = [
    ("core.fsmonitor", "false"),
    ("core.hooksPath", "/nonexistent"),
    ("core.pager", "cat"),
    ("log.showSignature", "false"),
    ("gpg.program", "false"),
    ("gpg.openpgp.program", "false"),
    ("gpg.ssh.program", "false"),
    ("gpg.x509.program", "false"),
];

/// The bubblewrap the jail needs, as messages say it.
const NEEDED: &str =
    "a bubblewrap with --ro-bind-fd (0.10 or later, or a distribution's patched 0.9)";

/// What a shell in a jail that isolates finds, as the readiness check (`isolation_check`) runs
/// it: the marker file, the home folder and the drives as its arguments, taskman's own namespaces
/// (`TASKMAN_NS`) and seccomp filter count (`TASKMAN_FILTERS`), and a repository bound by
/// descriptor. It must see none of the marker, the home folder, the usual places of sockets or
/// the drives; hold no descriptor but its standard three (bubblewrap closed those it was given);
/// share none of taskman's namespaces; have a seccomp filter more than taskman (or, on a kernel
/// that doesn't count them, one on at all); have no capabilities; and make no user namespace. It
/// prints only `taskman-jail`, or a line for each that fails first. A descriptor is listed by the
/// shell's glob, whose own descriptor to the folder is closed by the time each is looked at.
const ISOLATED: &str = r#"
    marker=$1 home=$2
    shift 2
    for p in "$marker" "$home" /run /var/run /tmp/.X11-unix "$@"; do
        [ -e "$p" ] && echo "can see $p"
    done
    for f in /proc/$$/fd/*; do
        n=${f##*/}
        case $n in 0|1|2) continue ;; esac
        [ -L "$f" ] && echo "holds descriptor $n"
    done
    set -f
    for pair in $TASKMAN_NS; do
        n=${pair%%=*}
        inside=$(readlink "/proc/$$/ns/$n")
        [ -n "$inside" ] || echo "can't read its $n namespace"
        [ "$inside" = "${pair#*=}" ] && echo "shares taskman's $n namespace"
    done
    filters=$(sed -n 's/^Seccomp_filters:[[:space:]]*//p' "/proc/$$/status")
    if [ -n "$filters" ] && [ -n "$TASKMAN_FILTERS" ]; then
        [ "$filters" -gt "$TASKMAN_FILTERS" ] || echo "has no seccomp filter of its own"
    else
        grep -q '^Seccomp:[[:space:]]*2$' "/proc/$$/status" || echo "has no seccomp filter"
    fi
    grep -q '^CapEff:[[:space:]]*0*$' "/proc/$$/status" || echo "has capabilities"
    if command -v unshare >/dev/null; then
        unshare -U true 2>/dev/null && echo "can make a user namespace"
    else
        echo "can't check user namespaces: there's no unshare in the system's folders"
    fi
    echo taskman-jail
"#;

/// The namespaces a jail must have of its own (`ISOLATED`).
const NAMESPACES: [&str; 7] = ["user", "mnt", "net", "ipc", "uts", "pid", "cgroup"];

/// The command that runs `ISOLATED` in a jail: with the marker file, the home folder and this
/// machine's drives (`sandbox::drives`) to look for, and taskman's own namespaces and seccomp
/// filter count to compare with.
fn isolation_check(marker: &Path, home: &Path) -> Result<Command, String> {
    isolation_check_with(marker, home, &crate::sandbox::drives()?)
}

/// `isolation_check` with the drives given. Each of taskman's namespaces must be read: one left
/// out would never be compared.
fn isolation_check_with(marker: &Path, home: &Path, drives: &[PathBuf]) -> Result<Command, String> {
    let ns = NAMESPACES
        .iter()
        .map(|n| match std::fs::read_link(format!("/proc/self/ns/{n}")) {
            Ok(to) => Ok(format!("{n}={}", to.to_string_lossy())),
            Err(e) => Err(format!("couldn't read taskman's own {n} namespace to compare: {e}")),
        })
        .collect::<Result<Vec<String>, String>>()?;
    let filters = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            let line = s.lines().find_map(|l| l.strip_prefix("Seccomp_filters:"))?;
            Some(line.trim().to_string())
        })
        .unwrap_or_default();
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", ISOLATED, "sh"]).arg(marker).arg(home).args(drives);
    cmd.env("TASKMAN_NS", ns.join(" ")).env("TASKMAN_FILTERS", filters);
    Ok(cmd)
}

/// How long the jail's check may take when the caller has no time of its own.
const PROBE_LIMIT: Duration = Duration::from_secs(10);

/// How old a scratch repository of the jail's check must be to be taken for one a check that was
/// cut off left, and removed.
const STALE_CHECK: Duration = Duration::from_secs(600);

/// The git and bubblewrap a sandboxed session's host commands run, by absolute, resolved paths:
/// found once, at the session's start, and handed on (to its hook on its command line), so no
/// later `PATH` picks another.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Programs {
    pub git: PathBuf,
    pub bwrap: PathBuf,
}

impl Programs {
    /// git and bubblewrap as `path`'s absolute folders find them, resolved.
    pub fn find(path: &OsStr) -> Result<Programs, String> {
        let bwrap = crate::sandbox::resolve("bwrap", path).ok_or("bubblewrap isn't installed")?;
        let git = crate::sandbox::resolve("git", path).ok_or("git isn't on PATH")?;
        Ok(Programs { git, bwrap })
    }

    /// `find`, from no folder a sandboxed session can write (`writable`, each as given and
    /// resolved): a folder of `path`'s in or under one, as written or resolved, isn't looked in,
    /// and a program found that resolves into one is refused. Else a session could put its own
    /// git or bubblewrap where taskman's host commands find them.
    pub fn find_apart(path: &OsStr, writable: &[PathBuf]) -> Result<Programs, String> {
        let apart = |program| crate::sandbox::resolve_apart(program, path, writable);
        let bwrap = apart("bwrap")?
            .ok_or_else(|| format!("bubblewrap isn't installed: install {NEEDED}"))?;
        let git = apart("git")?.ok_or("git isn't on PATH")?;
        Ok(Programs { git, bwrap })
    }

    /// These, given on a command line: each absolute, and a file there now.
    pub fn given(git: &Path, bwrap: &Path) -> Result<Programs, String> {
        for p in [git, bwrap] {
            if !p.is_absolute() || !p.is_file() {
                return Err(format!("{} isn't a program here", crate::untrusted::path(p)));
            }
        }
        Ok(Programs { git: git.to_path_buf(), bwrap: bwrap.to_path_buf() })
    }
}

/// What a sandboxed session's host commands run with, fixed at the session's start and handed on:
/// the programs, taskman's state folder, which is their working folder and holds the jail's note,
/// and the home folder, from the system's user list (`util::passwd_home`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Host {
    pub programs: Programs,
    pub state: PathBuf,
    pub home: PathBuf,
}

impl Host {
    /// The host of the TUI's own steps for clones: git and bubblewrap on its `PATH`, from no
    /// folder a sandboxed session can write (`Programs::find_apart`), the home folder from the
    /// system's user list and the state folder. Looks at the disk, so on a worker.
    pub fn here(writable: &[PathBuf]) -> Result<Host, String> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let programs = Programs::find_apart(&path, writable)?;
        // A unit test's own home (`store::home`), never the developer's.
        #[cfg(test)]
        let home = crate::store::home();
        #[cfg(not(test))]
        let home = crate::util::passwd_home()?;
        Ok(Host { programs, state: crate::store::state_dir(), home })
    }

    /// The environment of every host command: where programs are (git's and bubblewrap's folders,
    /// then the system's), the home folder and the plain locale, and nothing else of taskman's,
    /// whose own environment a project's settings may have shaped. No locale is passed on, as a
    /// locale's name can be a path to locale files of anyone's.
    pub fn env(&self) -> Vec<(OsString, OsString)> {
        let mut folders: Vec<PathBuf> = [&self.programs.git, &self.programs.bwrap]
            .iter()
            .filter_map(|p| p.parent().map(Path::to_path_buf))
            .collect();
        folders.extend(SYSTEM_PATH.iter().map(PathBuf::from));
        let mut unique: Vec<PathBuf> = Vec::new();
        for f in folders {
            if !unique.contains(&f) {
                unique.push(f);
            }
        }
        vec![
            ("PATH".into(), std::env::join_paths(unique).unwrap_or_default()),
            ("HOME".into(), self.home.clone().into_os_string()),
            ("LC_ALL".into(), "C".into()),
        ]
    }

    /// `program` as a host command (`env`), in the state folder. `git` means the git in
    /// `programs`.
    pub fn command(&self, program: &Path) -> Command {
        let program = if program == Path::new("git") { &self.programs.git } else { program };
        let mut cmd = Command::new(program);
        let _ = std::fs::create_dir_all(&self.state);
        cmd.env_clear().envs(self.env()).current_dir(&self.state);
        cmd
    }

    /// git as a host command with no configuration of the user's: for repositories taskman makes
    /// for itself. It's ended with the thread that started it (`PR_SET_PDEATHSIG`), so a git
    /// taskman was running when it ended (a crash, a kill) never goes on writing a clone that the
    /// next start's recovery deletes or makes again. By SIGTERM, on which git takes its lock
    /// files away first: this git writes the user's repository too (its branch), which a lock
    /// left behind would stop. Only git gets the signal: what it runs (`index-pack`,
    /// `upload-pack`) ends as its pipes close.
    pub(crate) fn own_git(&self) -> Command {
        use std::os::unix::process::CommandExt;
        let mut cmd = self.command(Path::new("git"));
        cmd.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
        let parent = std::process::id();
        // prctl is variadic, and reads an unsigned long.
        let signal = libc::c_ulong::from(libc::SIGTERM.cast_unsigned());
        // SAFETY: between fork and exec it calls only prctl and getppid, which are
        // async-signal-safe, reads numbers copied in before and allocates nothing.
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, signal) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // Ended already, before the signal was asked for.
                if libc::getppid().cast_unsigned() != parent {
                    return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
        cmd
    }

    /// Whether the jail may show folder `p` too, as one git needs (`git_files`): a folder under
    /// the system's or `OTHER_ROOTS`, and nothing that is, holds or is inside the home folder or
    /// the state folder, each as given and resolved, or in the places a session's temporary files
    /// and sockets are.
    fn bindable(&self, p: &Path) -> bool {
        let mut private = vec![self.home.clone(), self.state.clone()];
        private
            .extend([&self.home, &self.state].iter().filter_map(|p| std::fs::canonicalize(p).ok()));
        let shared = ["/tmp", "/var/tmp", "/dev", "/run", "/var/run", "/proc", "/sys"];
        let mut roots = SYSTEM.iter().chain(&OTHER_ROOTS);
        p.is_absolute()
            && roots.any(|r| p.starts_with(r))
            && !private.iter().any(|h| h.starts_with(p) || p.starts_with(h))
            && !shared.iter().any(|s| p.starts_with(s))
    }
}

/// What a jail that worked found, for every jail after it: kept in this process and in taskman's
/// state (`READY_FILE`), for the git and bubblewrap it worked with (`Stamps`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Ready {
    stamps: Stamps,
    /// git's folder of helper programs (`git --exec-path`), where `git-upload-pack` is.
    exec_path: PathBuf,
    /// The folders git needs outside the system's that the jail shows too (`git_files`).
    binds: Vec<PathBuf>,
}

/// The git and bubblewrap a jail ran with, each by its path, size and modification time: a
/// different one (git upgraded) needs checking again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Stamps {
    git: (PathBuf, u64, i64),
    bwrap: (PathBuf, u64, i64),
}

impl Stamps {
    fn of(programs: &Programs) -> Option<Stamps> {
        use std::os::unix::fs::MetadataExt;
        let stamp = |p: &Path| {
            let m = std::fs::metadata(p).ok()?;
            Some((p.to_path_buf(), m.len(), m.mtime()))
        };
        Some(Stamps { git: stamp(&programs.git)?, bwrap: stamp(&programs.bwrap)? })
    }
}

/// Each jail that worked in this process, by what it ran with: a TUI whose sessions found
/// different gits, and each test with its own state folder, keep theirs apart.
static READY: Mutex<Option<HashMap<Host, Ready>>> = Mutex::new(None);

/// Where the jails that worked are noted, in the state folder, so each hook, a process of its
/// own, needn't check again. A list, one for each git and bubblewrap.
const READY_FILE: &str = "jail-ready.json";

fn ready(host: &Host) -> Option<Ready> {
    let ready = READY.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    ready.as_ref().and_then(|m| m.get(host)).cloned()
}

fn keep(host: &Host, r: Option<Ready>) {
    let mut ready = READY.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let map = ready.get_or_insert_with(HashMap::new);
    match r {
        Some(r) => map.insert(host.clone(), r),
        None => map.remove(host),
    };
}

#[cfg(test)]
thread_local! {
    /// How many times `probe` ran on this thread.
    static PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Why nothing runs in a jail here for `host`, if so (`missing_within`), given the usual time.
pub fn missing(host: &Host) -> Option<String> {
    missing_within(host, PROBE_LIMIT)
}

/// Why nothing runs in a jail here for `host`, within `limit`: not Linux, an architecture taskman
/// has no seccomp filter for, a bubblewrap without the options the jail takes or kept from making
/// its namespaces (Ubuntu's AppArmor restriction, a container), one that runs commands without
/// isolating them (a stand-in that drops its options), or a git that doesn't run in it. Found by
/// running the jailed git itself on a scratch repository (`probe`). A jail that worked, with the
/// same git and bubblewrap, is taken as working, from this process or the state folder; nothing
/// that failed is kept, so one slow start doesn't keep the jail off.
pub fn missing_within(host: &Host, limit: Duration) -> Option<String> {
    if !cfg!(target_os = "linux") {
        return Some("taskman's jail needs Linux".into());
    }
    if seccomp_filter().is_none() {
        return Some("taskman's jail doesn't run on this processor's architecture".into());
    }
    let Some(stamps) = Stamps::of(&host.programs) else {
        return Some("git or bubblewrap isn't there any more".into());
    };
    if ready(host).is_some_and(|r| r.stamps == stamps && still_there(host, &r)) {
        return None;
    }
    let file = host.state.join(READY_FILE);
    let noted: Vec<Ready> =
        std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    if let Some(r) = noted.iter().find(|r| r.stamps == stamps && still_there(host, r)) {
        keep(host, Some(r.clone()));
        return None;
    }
    keep(host, None);
    match probe(host, stamps, Instant::now() + limit) {
        Ok(r) => {
            let mut list: Vec<Ready> = noted
                .into_iter()
                .filter(|n| {
                    n.stamps.git.0 != r.stamps.git.0 || n.stamps.bwrap.0 != r.stamps.bwrap.0
                })
                .collect();
            list.push(r.clone());
            if let Ok(text) = serde_json::to_vec(&list) {
                let _ = crate::store::write_atomic(&file, &text);
            }
            keep(host, Some(r));
            None
        }
        Err(why) => Some(why),
    }
}

/// Whether what a jail that worked found is still so: its helper folder and every folder it shows
/// still there (a library upgrade can move them), each in its own resolved form (no `..`, no link
/// on the way, which bubblewrap would follow) and one the jail may show (`Host::bindable`), so a
/// note can't add the home folder, `/etc` or a drive.
fn still_there(host: &Host, r: &Ready) -> bool {
    let resolved = |p: &Path| std::fs::canonicalize(p).is_ok_and(|c| c == p);
    let fine = |p: &Path| p.is_dir() && resolved(p) && host.bindable(p);
    fine(&r.exec_path) && r.binds.iter().all(|b| fine(b))
}

/// Checks that the jail runs and isolates: bubblewrap has the options it takes, a shell in the
/// jail passes `ISOLATED`, and the git programs taskman runs there work (`git-upload-pack`
/// advertising a scratch repository's refs, and `git` reading it). What it found, or why it didn't
/// work, naming the git, all by `until`. A reason that starts "bubblewrap" is bubblewrap's own.
fn probe(host: &Host, stamps: Stamps, until: Instant) -> Result<Ready, String> {
    #[cfg(test)]
    PROBES.with(|p| p.set(p.get() + 1));
    let left = || until.saturating_duration_since(Instant::now());
    // The system's folders are shown whole, without `bindable`'s look at what's in them.
    let private = [&host.home, &host.state];
    let resolved = private.iter().filter_map(|p| std::fs::canonicalize(p).ok());
    let mut all = private.iter().map(|p| p.to_path_buf()).chain(resolved);
    if let Some(p) = all.find(|p| SYSTEM.iter().any(|s| p.starts_with(s))) {
        return Err(format!(
            "{} is in the system's folders, which taskman's jail shows whole, so it can't keep it \
             out",
            crate::untrusted::path(&p)
        ));
    }
    options(host, left())?;
    let exec_path = exec_path_by(host, left())
        .ok_or("git didn't say where its programs are (git --exec-path)".to_string())?;
    let binds = git_files(host, &exec_path, left())?;
    sweep_checks(&host.state);
    let repo = scratch_repository(host, left())
        .map_err(|e| format!("couldn't make a repository to check the jail with: {e}"))?;
    let marker = repo.with_extension("marker");
    let result = std::fs::write(&marker, "outside")
        .map_err(|e| format!("couldn't make a file to check the jail with: {e}"))
        .and_then(|()| try_jail(host, &exec_path, &binds, &repo, &marker, left));
    let _ = std::fs::remove_file(&marker);
    let _ = std::fs::remove_dir_all(&repo);
    result.map(|()| Ready { stamps, exec_path, binds })
}

/// Whether the bubblewrap here takes the options the jail needs, as its help lists them: binding
/// a descriptor, a seccomp filter from one, and keeping further user namespaces out. Never judged
/// by its version: distributions add `--ro-bind-fd` (0.10) to older ones. What they do is checked
/// by running them (`ISOLATED`).
fn options(host: &Host, limit: Duration) -> Result<(), String> {
    let mut cmd = host.command(&host.programs.bwrap);
    cmd.arg("--help");
    let o = crate::proc::run(&mut cmd, limit).map_err(|e| format!("bubblewrap didn't run: {e}"))?;
    let help =
        format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let lacking: Vec<&str> = ["--ro-bind-fd", "--add-seccomp-fd", "--disable-userns"]
        .into_iter()
        .filter(|opt| !help.contains(opt))
        .collect();
    if lacking.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "bubblewrap here lacks {}, which taskman's jail needs: install {NEEDED}",
            lacking.join(", ")
        ))
    }
}

/// Runs the probe's checks in jails: the shell's, then git's.
fn try_jail(
    host: &Host,
    exec_path: &Path,
    binds: &[PathBuf],
    repo: &Path,
    marker: &Path,
    left: impl Fn() -> Duration,
) -> Result<(), String> {
    let named = crate::untrusted::path(&host.programs.git);
    let upload = exec_path.join("git-upload-pack");
    let mut upload_cmd = Command::new(&upload);
    upload_cmd.args(["--advertise-refs", GIT_DIR]);
    let mut git_cmd = Command::new(&host.programs.git);
    git_cmd.args(["--git-dir", GIT_DIR, "rev-parse", "HEAD"]);
    let tries: [(Command, &str); 3] = [
        (isolation_check(marker, &host.home)?, "taskman-jail"),
        (upload_cmd, "refs/heads/"),
        (git_cmd, ""),
    ];
    let repo = GitDir::open_bare(repo)
        .map_err(|e| format!("couldn't open the repository to check the jail with: {e}"))?;
    for (n, (cmd, expect)) in tries.into_iter().enumerate() {
        let jailed = wrap_with(host, binds, &cmd, &[(&repo, GIT_DIR)])?;
        let shown = crate::untrusted::path(Path::new(cmd.get_program()));
        let said = |o: &std::process::Output| {
            crate::untrusted::line(String::from_utf8_lossy(&o.stderr).trim()).to_string()
        };
        match jailed.run(left()) {
            Ok(o) if n == 0 && o.status.success() => {
                let out = String::from_utf8_lossy(&o.stdout).trim().to_string();
                if out != expect {
                    let seen = out.lines().filter(|l| *l != expect).collect::<Vec<_>>().join("; ");
                    return Err(format!(
                        "bubblewrap ran a command without isolating it: {}",
                        crate::untrusted::line(&seen)
                    ));
                }
            }
            Ok(o) if o.status.success() && String::from_utf8_lossy(&o.stdout).contains(expect) => {}
            Ok(o) if n == 0 => {
                return Err(format!(
                    "bubblewrap couldn't start a jail: {}; the jail needs /bin/sh, grep, sed, \
                     readlink and unshare in the system's folders",
                    said(&o)
                ));
            }
            Err(e) if n == 0 => return Err(format!("bubblewrap couldn't start a jail: {e}")),
            Ok(o) => {
                return Err(format!(
                    "{shown} (the git at {named}) doesn't run in taskman's jail: {}",
                    said(&o)
                ));
            }
            Err(e) => return Err(format!("{shown} didn't run in taskman's jail: {e}")),
        }
    }
    Ok(())
}

/// Removes the scratch repositories of checks that were cut off (`STALE_CHECK`) from `state`.
fn sweep_checks(state: &Path) {
    let Ok(entries) = std::fs::read_dir(state) else { return };
    for e in entries.flatten() {
        let name = e.file_name();
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > STALE_CHECK));
        if name.as_bytes().starts_with(b"jail-check-") && old {
            let p = e.path();
            let _ = std::fs::remove_dir_all(&p).or_else(|_| std::fs::remove_file(&p));
        }
    }
}

/// A bare repository of taskman's own, with one commit on the empty tree, for `probe`, made
/// within `limit` in a new folder of the state folder for this check alone, which the caller
/// removes. Made by git's plumbing with no configuration of the user's and no index or working
/// files, so nothing in it runs a program of anyone's.
fn scratch_repository(host: &Host, limit: Duration) -> std::io::Result<PathBuf> {
    let until = Instant::now() + limit;
    let left = || until.saturating_duration_since(Instant::now());
    std::fs::create_dir_all(&host.state)?;
    let repo = host.state.join(format!("jail-check-{}", crate::util::random_hex()?));
    std::fs::create_dir(&repo)?;
    let made = (|| {
        let run = |cmd: &mut Command, input: Option<Vec<u8>>| -> std::io::Result<String> {
            let o = match input {
                Some(i) => crate::proc::run_with_input(cmd, i, left())?,
                None => crate::proc::run(cmd, left())?,
            };
            if !o.status.success() {
                return Err(std::io::Error::other(
                    crate::untrusted::line(String::from_utf8_lossy(&o.stderr).trim()).to_string(),
                ));
            }
            Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
        };
        let git = || {
            let mut cmd = host.own_git();
            cmd.arg("--git-dir").arg(&repo);
            cmd
        };
        run(host.own_git().args(["init", "-q", "--bare"]).arg(&repo), None)?;
        run(git().args(["symbolic-ref", "HEAD", "refs/heads/main"]), None)?;
        let tree = run(git().args(["hash-object", "-t", "tree", "-w", "--stdin"]), Some(vec![]))?;
        let commit = run(
            git()
                .args(["commit-tree", &tree, "-m", "check"])
                .env("GIT_AUTHOR_NAME", "taskman")
                .env("GIT_AUTHOR_EMAIL", "taskman@localhost")
                .env("GIT_COMMITTER_NAME", "taskman")
                .env("GIT_COMMITTER_EMAIL", "taskman@localhost"),
            None,
        )?;
        run(git().args(["update-ref", "refs/heads/main", &commit]), None)?;
        Ok(())
    })();
    match made {
        Ok(()) => Ok(repo),
        Err(e) => {
            let _ = std::fs::remove_dir_all(&repo);
            Err(e)
        }
    }
}

/// A command ready to run in a jail, with the descriptors it hands bubblewrap: its arguments
/// name them by number, so they're held here until it's run, and the command isn't handed out.
pub struct Jailed {
    cmd: Command,
    _fds: Vec<OwnedFd>,
}

impl Jailed {
    /// Runs it within `limit` (`proc::run`).
    pub fn run(mut self, limit: Duration) -> std::io::Result<std::process::Output> {
        crate::proc::run(&mut self.cmd, limit).map_err(spawn_error)
    }

    /// Runs it within `limit`, with what it writes bounded (`proc::run_bounded`), stopped past
    /// `cap` bytes on stdout if given: for a program whose output the session chooses.
    pub fn run_bounded(
        mut self,
        limit: Duration,
        cap: Option<usize>,
    ) -> std::io::Result<std::process::Output> {
        crate::proc::run_bounded(&mut self.cmd, limit, cap).map_err(spawn_error)
    }
}

/// A jail's start that failed, said: `ENOTRECOVERABLE`, which nothing else on the way to a
/// start gives, is `close_others_on_exec`'s refusal of a limit on open descriptors too high to go
/// through one by one.
fn spawn_error(e: std::io::Error) -> std::io::Error {
    if e.raw_os_error() == Some(libc::ENOTRECOVERABLE) {
        std::io::Error::other(
            "taskman couldn't close its descriptors before starting a jail: too many are allowed \
             to go through one by one on this kernel; lower the limit (ulimit -n)",
        )
    } else {
        e
    }
}

/// bubblewrap's arguments for a jail, up to the `--` before the command: an empty root with the
/// system's folders (`SYSTEM`, `LOADER`) and `binds` (git's own, outside them) read-only, a fresh
/// `/dev`, `/proc` and empty `/tmp`; each of `fds` (a descriptor and where it goes) bound
/// read-only; the seccomp filter from `seccomp`; no
/// network or other namespaces of the host's, no further user namespaces, no capabilities, and no
/// way back to the terminal. The jail starts in `/`.
fn arguments(binds: &[PathBuf], fds: &[(RawFd, &str)], seccomp: RawFd) -> Vec<OsString> {
    let mut args: Vec<OsString> = Vec::new();
    let mut add = |words: &[&OsStr]| args.extend(words.iter().map(|w| w.to_os_string()));
    for p in SYSTEM.iter().map(Path::new) {
        match std::fs::symlink_metadata(p) {
            Ok(m) if m.file_type().is_symlink() => {
                if let Ok(to) = std::fs::read_link(p) {
                    add(&["--symlink".as_ref(), to.as_os_str(), p.as_os_str()]);
                }
            }
            Ok(m) if m.is_dir() => add(&["--ro-bind".as_ref(), p.as_os_str(), p.as_os_str()]),
            _ => {}
        }
    }
    for p in LOADER.iter().map(Path::new) {
        add(&["--ro-bind-try".as_ref(), p.as_os_str(), p.as_os_str()]);
    }
    add(&["--dev".as_ref(), "/dev".as_ref(), "--proc".as_ref(), "/proc".as_ref()]);
    add(&["--tmpfs".as_ref(), "/tmp".as_ref()]);
    for p in binds {
        add(&["--ro-bind".as_ref(), p.as_os_str(), p.as_os_str()]);
    }
    for (fd, to) in fds {
        let fd = fd.to_string();
        add(&["--ro-bind-fd".as_ref(), fd.as_ref(), to.as_ref()]);
    }
    let seccomp = seccomp.to_string();
    add(&["--add-seccomp-fd".as_ref(), seccomp.as_ref()]);
    for w in [
        "--unshare-all",
        "--unshare-user",
        "--disable-userns",
        "--die-with-parent",
        "--new-session",
        "--cap-drop",
        "ALL",
        "--chdir",
        "/",
    ] {
        add(&[w.as_ref()]);
    }
    args
}

/// Lets `cmd`'s process keep `fds` open across its start, at the same numbers, and no other
/// descriptor but its standard three: any taskman holds that isn't close-on-exec (one a library
/// opened) is closed at the start, so nothing but what it's given reaches a jail.
fn only_open(cmd: &mut Command, fds: &[RawFd]) {
    use std::os::unix::process::CommandExt;
    let fds = fds.to_vec();
    // SAFETY: the closure runs in the child between fork and exec, and makes only system calls
    // (close_range, getrlimit, fcntl), which are async-signal-safe, on descriptors of its own.
    unsafe {
        cmd.pre_exec(move || {
            close_others_on_exec()?;
            for &fd in &fds {
                if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
}

/// Makes every descriptor from 3 up close-on-exec, in a child between fork and exec: by
/// `close_range` (Linux 5.11), or else one by one up to the limit on descriptors, refusing the
/// start (`ENOTRECOVERABLE`, which `spawn_error` explains) when that's too high to go through.
/// Nothing in it allocates. The one-by-one way stops at the limit, which taskman never lowers, so
/// no descriptor of its own is above it.
pub(crate) fn close_others_on_exec() -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let (first, last): (libc::c_uint, libc::c_uint) = (3, libc::c_uint::MAX);
        // SAFETY: close_range takes three integers and only changes this process's descriptors.
        let rc =
            unsafe { libc::syscall(libc::SYS_close_range, first, last, libc::CLOSE_RANGE_CLOEXEC) };
        if rc == 0 {
            return Ok(());
        }
    }
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: getrlimit writes into `limit`, which is this frame's.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let top = RawFd::try_from(limit.rlim_cur)
        .ok()
        .filter(|&n| n <= 1 << 20)
        .ok_or_else(|| std::io::Error::from_raw_os_error(libc::ENOTRECOVERABLE))?;
    for fd in 3..top {
        // SAFETY: fcntl on a descriptor that may not be open fails with EBADF, which is fine.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    Ok(())
}

/// The calls the seccomp filter refuses on this architecture, and its numbers: the
/// architecture's `AUDIT_ARCH`, and the bit from which call numbers are another ABI's (x32). None
/// on an architecture taskman has no numbers for.
struct Refused {
    arch: u32,
    /// socket, io_uring_setup, add_key, request_key, keyctl
    calls: [u32; 5],
    x32: Option<u32>,
}

/// The architecture's `AUDIT_ARCH` and the bit from which numbers are another ABI's, which libc
/// doesn't give.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const ARCH: Option<(u32, Option<u32>)> = Some((0xc000_003e, Some(0x4000_0000)));
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const ARCH: Option<(u32, Option<u32>)> = Some((0xc000_00b7, None));
#[cfg(not(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64"))))]
const ARCH: Option<(u32, Option<u32>)> = None;

/// The numbers as libc has them for the architecture taskman is built for, so none can drift.
fn refused() -> Option<Refused> {
    let (arch, x32) = ARCH?;
    #[cfg(target_os = "linux")]
    let calls = [
        libc::SYS_socket,
        libc::SYS_io_uring_setup,
        libc::SYS_add_key,
        libc::SYS_request_key,
        libc::SYS_keyctl,
    ];
    #[cfg(not(target_os = "linux"))]
    let calls: [i64; 5] = [0; 5];
    let calls = calls.map(|n| u32::try_from(n).ok());
    let calls = [calls[0]?, calls[1]?, calls[2]?, calls[3]?, calls[4]?];
    Some(Refused { arch, calls, x32 })
}

/// The seccomp filter every jail gets, as bubblewrap takes it (a classic BPF program): `socket`
/// and `io_uring_setup` refused, so nothing in the jail opens a socket of any kind (a unix socket
/// it could reach, a `vsock` to the host), and the kernel's keyrings (`add_key`, `request_key`,
/// `keyctl`), where a login's tickets can be; a call from another architecture's numbering ends
/// the process. None on an architecture taskman has no numbers for.
fn seccomp_filter() -> Option<Vec<u8>> {
    let Refused { arch, calls, x32 } = refused()?;
    const LD_ABS_W: u16 = 0x20;
    const JEQ_K: u16 = 0x15;
    const JGE_K: u16 = 0x35;
    const RET_K: u16 = 0x06;
    const ALLOW: u32 = 0x7fff_0000;
    const KILL_PROCESS: u32 = 0x8000_0000;
    const ERRNO_EPERM: u32 = 0x0005_0000 | 1;
    let mut prog: Vec<(u16, u8, u8, u32)> = vec![
        (LD_ABS_W, 0, 0, 4), // the architecture
        (JEQ_K, 1, 0, arch),
        (RET_K, 0, 0, KILL_PROCESS),
        (LD_ABS_W, 0, 0, 0), // the call's number
    ];
    if let Some(bit) = x32 {
        prog.extend([(JGE_K, 0, 1, bit), (RET_K, 0, 0, KILL_PROCESS)]);
    }
    for nr in calls {
        prog.extend([(JEQ_K, 0, 1, nr), (RET_K, 0, 0, ERRNO_EPERM)]);
    }
    prog.push((RET_K, 0, 0, ALLOW));
    Some(encode(&prog))
}

/// The seccomp filter a sandboxed session's CLI runs under (`sandbox::cage`), as bubblewrap's
/// `--seccomp` takes it: an `ioctl` whose request's low 32 bits are `TIOCSTI` or `TIOCLINUX`
/// fails with EPERM, so nothing in the jail can type into the terminal it was given, or read and
/// select on a Linux console. The kernel truncates the request to 32 bits, so only the low word is
/// compared: a request with a high bit set is the same call (CVE-2019-10063). A call through
/// another ABI (i386's `int 0x80`, x32) fails too, as its numbers aren't the ones compared. Not
/// `socket`, unlike `seccomp_filter`: the CLI needs the network. Everything else is allowed. None
/// on an architecture taskman has no numbers for, and on a big-endian one, where the low word of
/// an argument is at another offset.
pub fn cli_filter() -> Option<Vec<u8>> {
    if cfg!(target_endian = "big") {
        return None;
    }
    let (arch, x32) = ARCH?;
    let ioctl = u32::try_from(libc::SYS_ioctl).ok()?;
    let sti = u32::try_from(libc::TIOCSTI).ok()?;
    let console = u32::try_from(libc::TIOCLINUX).ok()?;
    const LD_ABS_W: u16 = 0x20;
    const JEQ_K: u16 = 0x15;
    const JSET_K: u16 = 0x45;
    const RET_K: u16 = 0x06;
    const ALLOW: u32 = 0x7fff_0000;
    const ERRNO_EPERM: u32 = 0x0005_0000 | 1;
    // struct seccomp_data: int nr; u32 arch; u64 instruction_pointer; u64 args[6]. So args[1] is
    // at 24, and its low word is there too on a little-endian machine.
    const ARG1_LOW: u32 = 24;
    let mut prog: Vec<(u16, u8, u8, u32)> = vec![
        (LD_ABS_W, 0, 0, 4), // the architecture
        (JEQ_K, 1, 0, arch),
        (RET_K, 0, 0, ERRNO_EPERM),
        (LD_ABS_W, 0, 0, 0), // the call's number
    ];
    if let Some(bit) = x32 {
        prog.extend([(JSET_K, 0, 1, bit), (RET_K, 0, 0, ERRNO_EPERM)]);
    }
    prog.extend([
        (JEQ_K, 0, 3, ioctl),
        (LD_ABS_W, 0, 0, ARG1_LOW),
        (JEQ_K, 2, 0, sti),
        (JEQ_K, 1, 0, console),
        (RET_K, 0, 0, ALLOW),
        (RET_K, 0, 0, ERRNO_EPERM),
    ]);
    Some(encode(&prog))
}

/// A classic BPF program as the kernel takes it: each instruction's code, jumps and constant, in
/// this machine's byte order.
fn encode(prog: &[(u16, u8, u8, u32)]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(prog.len() * 8);
    for &(code, jt, jf, k) in prog {
        bytes.extend(code.to_ne_bytes());
        bytes.extend([jt, jf]);
        bytes.extend(k.to_ne_bytes());
    }
    bytes
}

/// A pipe's reading end holding the seccomp filter, for bubblewrap to read once.
fn seccomp_fd() -> Result<OwnedFd, String> {
    let filter = seccomp_filter().ok_or("taskman's jail doesn't run on this architecture")?;
    filter_pipe(&filter, true)
}

/// A pipe's reading end holding `filter`, for bubblewrap to read once: closed on exec when
/// `cloexec`, else left open for a program exec'd next (`sandbox::cage::exec`). The writing end
/// is closed, so bubblewrap reads to its end.
pub(crate) fn filter_pipe(filter: &[u8], cloexec: bool) -> Result<OwnedFd, String> {
    use std::io::Write;
    let mut ends = [0 as RawFd; 2];
    #[cfg(target_os = "linux")]
    // SAFETY: pipe2 writes two descriptors into `ends`, which has room for them.
    let made = unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) };
    #[cfg(not(target_os = "linux"))]
    let made = -1;
    if made != 0 {
        return Err(format!("couldn't make a pipe: {}", std::io::Error::last_os_error()));
    }
    // SAFETY: pipe2 succeeded, so both are open descriptors of this process's alone.
    let (read, write) = unsafe {
        use std::os::fd::FromRawFd;
        (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1]))
    };
    // Far smaller than a pipe holds, so the write doesn't wait for a reader.
    std::fs::File::from(write)
        .write_all(filter)
        .map_err(|e| format!("couldn't write the jail's seccomp filter: {e}"))?;
    // SAFETY: fcntl on a descriptor this function owns.
    if !cloexec && unsafe { libc::fcntl(read.as_raw_fd(), libc::F_SETFD, 0) } == -1 {
        return Err(format!(
            "couldn't pass on the seccomp filter: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(read)
}

/// The folders git needs to run that aren't the system's, resolved, for the jail to show (a git
/// in `/opt`, or Nix's): those of git and of its helpers in `exec_path`, and those of the
/// libraries and loader its programs load with the jail's cleared environment, as `ldd` names
/// them. Err when one is a folder the jail may not show (`Host::bindable`): a git in the home
/// folder, or Linuxbrew's, say.
fn git_files(host: &Host, exec_path: &Path, limit: Duration) -> Result<Vec<PathBuf>, String> {
    let until = Instant::now() + limit;
    let upload = exec_path.join("git-upload-pack");
    let mut found: Vec<PathBuf> = vec![exec_path.to_path_buf()];
    for bin in [host.programs.git.as_path(), upload.as_path()] {
        let bin = std::fs::canonicalize(bin).unwrap_or_else(|_| bin.to_path_buf());
        found.extend(bin.parent().map(Path::to_path_buf));
        found.extend(libraries(host, &bin, until.saturating_duration_since(Instant::now())));
    }
    let system = |p: &Path| SYSTEM.iter().any(|s| p.starts_with(s));
    let mut out: Vec<PathBuf> = found.into_iter().filter(|p| !system(p)).collect();
    out.sort();
    out.dedup();
    if let Some(p) = out.iter().find(|p| !host.bindable(p)) {
        return Err(format!(
            "git needs {}, which taskman's jail doesn't show: it shows only the system's folders, \
             /opt and /nix/store, so a git in the home folder or Linuxbrew's doesn't run in it; \
             use the system's git",
            crate::untrusted::path(p)
        ));
    }
    // One inside another is shown with it.
    let outer = out.iter().filter(|p| !out.iter().any(|o| o != *p && p.starts_with(o)));
    Ok(outer.cloned().collect())
}

/// The folders of the shared libraries and loader `bin` loads, resolved, as `ldd` lists them run
/// with the environment the jail gives a command (no `LD_PRELOAD` or `LD_LIBRARY_PATH`).
fn libraries(host: &Host, bin: &Path, limit: Duration) -> Vec<PathBuf> {
    let mut cmd = host.command(Path::new("ldd"));
    cmd.arg(bin);
    let Ok(o) = crate::proc::run(&mut cmd, limit) else { return Vec::new() };
    loaded_from(&String::from_utf8_lossy(&o.stdout))
        .into_iter()
        .filter_map(|p| std::fs::canonicalize(p).ok())
        .filter_map(|p| p.parent().map(Path::to_path_buf))
        .collect()
}

/// The absolute paths in `ldd`'s output: each library after `=>`, and the loader on a line of its
/// own.
fn loaded_from(ldd: &str) -> Vec<PathBuf> {
    ldd.lines()
        .filter_map(|line| {
            let line = line.trim();
            let named = line.split_once("=>").map_or(line, |(_, after)| after.trim());
            let path = named.split_whitespace().next()?;
            path.starts_with('/').then(|| PathBuf::from(path))
        })
        .collect()
}

/// git's folder of helper programs, where `git-upload-pack` is, as the jail for `host` last
/// found it (`missing`, which callers ask first).
pub fn exec_path(host: &Host) -> Option<PathBuf> {
    ready(host).map(|r| r.exec_path)
}

/// git's folder of helper programs (`git --exec-path`), asked within `limit`.
fn exec_path_by(host: &Host, limit: Duration) -> Option<PathBuf> {
    let mut cmd = host.own_git();
    cmd.arg("--exec-path");
    let o = crate::proc::run(&mut cmd, limit).ok()?;
    let text = String::from_utf8_lossy(&o.stdout).trim().to_string();
    (o.status.success() && !text.is_empty())
        .then(|| PathBuf::from(text))
        .and_then(|p| std::fs::canonicalize(p).ok())
}

/// The environment a command in the jail gets: the host commands' `PATH` (`Host::env`), the plain
/// locale, git's configuration pinned (`PINS`) with none of the system's, and `extra` on top; no
/// home folder, which isn't there.
fn environment<'a>(
    host: &Host,
    extra: impl Iterator<Item = (&'a OsStr, &'a OsStr)>,
) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> =
        host.env().into_iter().filter(|(k, _)| k == "PATH" || k == "LC_ALL").collect();
    env.push(("GIT_CONFIG_NOSYSTEM".into(), "1".into()));
    env.push(("GIT_CONFIG_COUNT".into(), PINS.len().to_string().into()));
    for (n, (k, v)) in PINS.iter().enumerate() {
        env.push((format!("GIT_CONFIG_KEY_{n}").into(), (*k).into()));
        env.push((format!("GIT_CONFIG_VALUE_{n}").into(), (*v).into()));
    }
    env.extend(extra.map(|(k, v)| (k.to_os_string(), v.to_os_string())));
    env
}

/// `cmd` to run in a jail (`arguments`) for `host`, with each of `git_dirs` at its place:
/// bubblewrap running it with its arguments and the environment it was given, and nothing else
/// of taskman's. `git` means the git in `programs`.
/// Whether the jail works is the caller's to have checked (`missing`).
pub fn wrap(host: &Host, cmd: &Command, git_dirs: &[(&GitDir, &str)]) -> Result<Jailed, String> {
    let binds = ready(host).map(|r| r.binds).ok_or("taskman's jail hasn't been checked")?;
    wrap_with(host, &binds, cmd, git_dirs)
}

fn wrap_with(
    host: &Host,
    binds: &[PathBuf],
    cmd: &Command,
    git_dirs: &[(&GitDir, &str)],
) -> Result<Jailed, String> {
    let program = if cmd.get_program() == "git" {
        host.programs.git.clone().into_os_string()
    } else {
        cmd.get_program().to_os_string()
    };
    let seccomp = seccomp_fd()?;
    // Copies of the descriptors, which the command holds, whenever its caller drops the folders.
    let mut owned = Vec::new();
    for (g, _) in git_dirs {
        owned.push(g.fd.try_clone().map_err(|e| format!("couldn't hold the clone's .git: {e}"))?);
    }
    let fds: Vec<(RawFd, &str)> =
        owned.iter().zip(git_dirs).map(|(fd, (_, to))| (fd.as_raw_fd(), *to)).collect();
    let mut jailed = host.command(&host.programs.bwrap);
    jailed
        .args(arguments(binds, &fds, seccomp.as_raw_fd()))
        .arg("--")
        .arg(program)
        .args(cmd.get_args());
    let given = cmd.get_envs().filter_map(|(k, v)| Some((k, v?)));
    jailed.env_clear().envs(environment(host, given));
    let mut open: Vec<RawFd> = fds.iter().map(|(fd, _)| *fd).collect();
    open.push(seccomp.as_raw_fd());
    only_open(&mut jailed, &open);
    owned.push(seccomp);
    Ok(Jailed { cmd: jailed, _fds: owned })
}

/// git's trace variables, each of which names a file or socket to open (git's `trace.c`,
/// `trace2/tr2_sysenv.c`).
const TRACES: [&str; 13] = [
    "GIT_TRACE",
    "GIT_TRACE2",
    "GIT_TRACE2_EVENT",
    "GIT_TRACE2_PERF",
    "GIT_TRACE_PACKET",
    "GIT_TRACE_PACKFILE",
    "GIT_TRACE_PERFORMANCE",
    "GIT_TRACE_SETUP",
    "GIT_TRACE_PACK_ACCESS",
    "GIT_TRACE_SHALLOW",
    "GIT_TRACE_CURL",
    "GIT_TRACE_REFS",
    "GIT_TRACE_FSMONITOR",
];

/// What serves a fetch from a clone in a jail (`upload_pack`): the words for git's
/// `--upload-pack`, and the descriptors they name by number, held until the fetch has run.
pub struct UploadPack {
    words: OsString,
    fds: Vec<OwnedFd>,
}

impl UploadPack {
    /// Runs the `git fetch` that `build` makes with the words, within `limit`, with the
    /// descriptors they name open for it and no other (`only_open`). The words are only handed
    /// out here, while the descriptors are held, so no number they name can be another file's;
    /// `build` mustn't keep them. The fetch reads no configuration of the user's or the system's
    /// and traces nothing: a trace target there would be a file or socket git opens without
    /// close-on-exec and hands, through its shell and bubblewrap, to the jail. `build` starts from
    /// `Host::command`, whose environment is cleared; each of git's trace variables is turned off
    /// here all the same, those known and any set.
    ///
    /// Its output is bounded (`proc::run_bounded`): the clone chooses what git says of it. With
    /// `cap`, stdout past that many bytes stops it: a clone chooses what a listing of its refs
    /// says.
    pub fn run(
        self,
        limit: Duration,
        cap: Option<usize>,
        build: impl FnOnce(&OsStr) -> Command,
    ) -> std::io::Result<std::process::Output> {
        let mut cmd = build(&self.words);
        cmd.env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null");
        let set: Vec<OsString> = std::env::vars_os()
            .map(|(k, _)| k)
            .chain(cmd.get_envs().map(|(k, _)| k.to_os_string()))
            .filter(|k| k.as_encoded_bytes().starts_with(b"GIT_TRACE"))
            .collect();
        for trace in TRACES.iter().map(OsString::from).chain(set) {
            cmd.env(trace, "0");
        }
        only_open(&mut cmd, &self.fds.iter().map(AsRawFd::as_raw_fd).collect::<Vec<_>>());
        crate::proc::run_bounded(&mut cmd, limit, cap).map_err(spawn_error)
    }
}

/// What serves a fetch from the clone `git_dir` from a jail: `git-upload-pack` there on it. git
/// adds the repository's path after the words; the jail serves its own `GIT_DIR` whatever that
/// says, so the words end with a comment that takes it. Programs by absolute paths, `env`
/// included, and each word quoted byte for byte.
pub fn upload_pack(host: &Host, git_dir: &GitDir) -> Result<UploadPack, String> {
    let exec = exec_path(host).ok_or("taskman's jail hasn't been checked")?;
    let program = exec.join("git-upload-pack");
    serve(host, git_dir, &[program.as_os_str(), GIT_DIR.as_ref()])
}

/// The words that run `command` in a jail with `git_dir` at `GIT_DIR`, through git's shell.
fn serve(host: &Host, git_dir: &GitDir, command: &[&OsStr]) -> Result<UploadPack, String> {
    let binds = ready(host).map(|r| r.binds).ok_or("taskman's jail hasn't been checked")?;
    let seccomp = seccomp_fd()?;
    let held =
        git_dir.fd.try_clone().map_err(|e| format!("couldn't hold the clone's .git: {e}"))?;
    let fds = [(held.as_raw_fd(), GIT_DIR)];
    let env_program = ["/usr/bin/env", "/bin/env"]
        .into_iter()
        .find(|p| Path::new(p).is_file())
        .ok_or("there's no env program in /usr/bin or /bin")?;
    let mut words: Vec<Vec<u8>> = vec![quote(env_program.as_bytes()), b"-i".to_vec()];
    for (k, v) in environment(host, std::iter::empty()) {
        let mut w = k.into_vec();
        w.push(b'=');
        w.extend(quote(v.as_bytes()));
        words.push(w);
    }
    // What git sets for the protocol version it speaks, through the shell.
    words.push(b"GIT_PROTOCOL=\"$GIT_PROTOCOL\"".to_vec());
    words.push(quote(host.programs.bwrap.as_os_str().as_bytes()));
    words.extend(arguments(&binds, &fds, seccomp.as_raw_fd()).iter().map(|a| quote(a.as_bytes())));
    words.push(b"--".to_vec());
    words.extend(command.iter().map(|w| quote(w.as_bytes())));
    words.push(b"#".to_vec());
    Ok(UploadPack { words: OsString::from_vec(words.join(&b' ')), fds: vec![held, seccomp] })
}

/// `bytes` as one shell word: in single quotes, each of its own as `'\''`.
fn quote(bytes: &[u8]) -> Vec<u8> {
    let mut out = vec![b'\''];
    for &b in bytes {
        if b == b'\'' {
            out.extend(b"'\\''");
        } else {
            out.push(b);
        }
    }
    out.push(b'\'');
    out
}

/// A clone's `.git`, opened once and checked, for jails to bind by its descriptor: whatever is
/// put at the path later, a jail shows the folder that was opened.
pub struct GitDir {
    fd: OwnedFd,
    /// (dev, ino) of the clone's folder, for the caller to compare with what it expects.
    pub root: (u64, u64),
}

impl GitDir {
    /// The clone at `folder`'s `.git`: the folder opened without following a link, then `.git`
    /// through it, also without following one, each a folder of its own (never a link or a
    /// `gitdir:` file, which would lead elsewhere).
    pub fn open(folder: &Path) -> std::io::Result<GitDir> {
        let (root, root_id) = open_folder(None, folder.as_os_str())?;
        let (git, _) = open_folder(Some(&root), OsStr::new(".git")).map_err(|e| {
            std::io::Error::other(format!(
                "{}/.git isn't a folder of its own: {e}",
                crate::untrusted::path(folder)
            ))
        })?;
        Ok(GitDir { fd: git, root: root_id })
    }

    /// Whether `name` is there in the folder, whatever it is, its last part not followed if it's
    /// a link (the folders on the way are: an `objects` linked elsewhere is looked in there); one
    /// that can't be looked at (a folder of mode 000 on the way, a file where a folder would be)
    /// counts as there. A look, not a guard: what's there can change after it.
    pub fn holds(&self, name: &str) -> bool {
        let Ok(c) = std::ffi::CString::new(name) else { return true };
        // SAFETY: an all-zero `stat` is a valid value for fstatat to fill in.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `c` is NUL-terminated and `st` a `stat` of our own; both outlive the call.
        let r = unsafe {
            libc::fstatat(self.fd.as_raw_fd(), c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW)
        };
        r == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT)
    }

    /// Whether `name` is there and could say something: as [`GitDir::holds`], but an empty
    /// plain file counts as not there. Claude Code's sandbox leaves empty files where it mounts
    /// over git's paths (`objects/info/alternates`, seen with 2.1.351), and git reads an empty
    /// list as none.
    pub fn holds_any(&self, name: &str) -> bool {
        let Ok(c) = std::ffi::CString::new(name) else { return true };
        // SAFETY: an all-zero `stat` is a valid value for fstatat to fill in.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `c` is NUL-terminated and `st` a `stat` of our own; both outlive the call.
        let r = unsafe {
            libc::fstatat(self.fd.as_raw_fd(), c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW)
        };
        if r != 0 {
            return std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT);
        }
        !(st.st_mode & libc::S_IFMT == libc::S_IFREG && st.st_size == 0)
    }

    /// A bare repository of taskman's own at `path`, opened as `open` opens a `.git`.
    fn open_bare(path: &Path) -> std::io::Result<GitDir> {
        let (fd, root) = open_folder(None, path.as_os_str())?;
        Ok(GitDir { fd, root })
    }
}

/// The folder `name` (in `dir`, or from here), opened for its path only, without following a
/// link, with its (dev, ino); Err when it isn't a folder.
fn open_folder(dir: Option<&OwnedFd>, name: &OsStr) -> std::io::Result<(OwnedFd, (u64, u64))> {
    use std::os::unix::fs::MetadataExt;
    #[cfg(target_os = "linux")]
    let only_path = libc::O_PATH;
    #[cfg(not(target_os = "linux"))]
    let only_path = libc::O_RDONLY;
    let flags = only_path | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let fd = open_at(dir, name, flags)?;
    let file = std::fs::File::from(fd);
    let m = file.metadata()?;
    if !m.is_dir() {
        return Err(std::io::Error::other("not a folder"));
    }
    Ok((OwnedFd::from(file), (m.dev(), m.ino())))
}

pub(crate) fn open_at(dir: Option<&OwnedFd>, name: &OsStr, flags: i32) -> std::io::Result<OwnedFd> {
    use std::os::fd::FromRawFd;
    let c = std::ffi::CString::new(name.as_bytes())
        .map_err(|_| std::io::Error::other("a path with a NUL in it"))?;
    let at = dir.map_or(libc::AT_FDCWD, AsRawFd::as_raw_fd);
    // SAFETY: `c` is a NUL-terminated string that outlives the call.
    let fd = unsafe { libc::openat(at, c.as_ptr(), flags) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: openat succeeded, so `fd` is an open descriptor this process alone holds.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// `git args` on the clone `git_dir`, in a jail that shows only it, read-only, at `GIT_DIR`, within
/// `limit`, its output past `cap` bytes stopping it (`proc::run_bounded`): for what taskman reads
/// of the clone's git folder (its refs, its HEAD), so a link the session put there leads nowhere.
/// The clone's own configuration applies, less what runs a program (`PINS`); in the jail it reads
/// only what the session could, and writes nothing. The output is the session's text. Err when
/// the jail doesn't run (`missing`).
pub fn git_in_clone(
    host: &Host,
    git_dir: &GitDir,
    args: &[&str],
    limit: Duration,
    cap: Option<usize>,
) -> std::io::Result<std::process::Output> {
    let until = Instant::now() + limit;
    if let Some(why) = missing_within(host, limit) {
        return Err(std::io::Error::other(why));
    }
    let mut cmd = Command::new("git");
    cmd.arg("--git-dir").arg(GIT_DIR).args(args);
    let jailed = wrap(host, &cmd, &[(git_dir, GIT_DIR)]).map_err(std::io::Error::other)?;
    jailed.run_bounded(until.saturating_duration_since(Instant::now()), cap)
}

/// For a test that needs the jail, on Linux, where a sandboxed session needs one: this machine's
/// git and bubblewrap with the test's state folder. Without a jail, the test is skipped with a
/// note of why, and fails on CI, which has one (as the service tests do without tmux).
#[cfg(test)]
pub fn require() -> Option<Host> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let host = Programs::find(&path).and_then(|programs| {
        let home = crate::util::passwd_home()?;
        Ok(Host { programs, state: crate::store::state_dir(), home })
    });
    let why = match &host {
        Ok(h) => missing(h),
        Err(e) => Some(e.clone()),
    };
    match why {
        None => host.ok(),
        Some(why) if std::env::var_os("CI").is_some() => {
            panic!("taskman's jail doesn't run on this CI runner: {why}")
        }
        Some(why) => {
            eprintln!(
                "skipped: this test needs taskman's jail, which doesn't run here ({why}); it needs \
                 {NEEDED}, able to make its namespaces"
            );
            None
        }
    }
}

/// An ioctl request as a number, whichever type libc gives it (`c_ulong`, or `c_int` on musl).
#[cfg(test)]
pub(crate) fn request<T>(r: T) -> u64
where
    u64: TryFrom<T>,
{
    u64::try_from(r).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[OsString]) -> Vec<String> {
        args.iter().map(|a| a.to_string_lossy().into()).collect()
    }

    fn stub_host() -> Host {
        Host {
            programs: Programs { git: "/opt/git/bin/git".into(), bwrap: "/usr/bin/bwrap".into() },
            state: "/home/tester/.local/state/taskman".into(),
            home: "/home/tester".into(),
        }
    }

    /// `cmd` run in a jail for `host`, with its output as text.
    fn run_in(host: &Host, cmd: &Command, git_dirs: &[(&GitDir, &str)]) -> (bool, String) {
        let o = wrap(host, cmd, git_dirs).unwrap().run(Duration::from_secs(10)).unwrap();
        let text =
            format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        (o.status.success(), text)
    }

    /// The jail is an allow-list: nothing of the host's root but the system's folders, the
    /// loader's files and what it's given, by path or descriptor, read-only, with its namespaces,
    /// no further user namespaces and the seccomp filter.
    #[test]
    fn the_jail_shows_only_what_its_given() {
        let args = strings(&arguments(&[PathBuf::from("/opt/git")], &[(7, GIT_DIR)], 9));
        let binds: Vec<&str> = args
            .windows(3)
            .filter(|w| w[0] == "--ro-bind" || w[0] == "--bind" || w[0] == "--ro-bind-try")
            .map(|w| w[1].as_str())
            .collect();
        let allowed = |b: &&str| SYSTEM.contains(b) || LOADER.contains(b) || *b == "/opt/git";
        assert!(binds.iter().all(allowed), "{binds:?}");
        assert!(!args.iter().any(|a| a == "--bind"), "something writable: {args:?}");
        assert!(binds.contains(&"/usr"), "{args:?}");
        assert!(args.windows(3).any(|w| w[0] == "--ro-bind-fd" && w[1] == "7" && w[2] == GIT_DIR));
        assert!(args.windows(2).any(|w| w[0] == "--add-seccomp-fd" && w[1] == "9"));
        for flag in ["--unshare-all", "--unshare-user", "--disable-userns", "--new-session"] {
            assert!(args.iter().any(|a| a == flag), "no {flag}: {args:?}");
        }
        assert!(args.windows(2).any(|w| w[0] == "--chdir" && w[1] == "/"));
    }

    /// From inside, a jail sees none of what isn't shown: a file of the test's, the home folder,
    /// `/run`; it has no network but loopback, and can neither make nor reach a socket.
    #[cfg(target_os = "linux")]
    #[test]
    fn nothing_outside_the_jail_can_be_seen_or_reached() {
        let Some(host) = require() else { return };
        let marker = crate::store::state_dir().join("outside.txt");
        std::fs::write(&marker, "x").unwrap();
        // In a short folder of its own in the temporary folder, as a socket's path must be (108
        // bytes), which one in the test's scratch folder, named after the test, may not be; so
        // CI's check that tests leave nothing there sees it if it's left.
        struct Gone(std::path::PathBuf);
        impl Drop for Gone {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let name = format!("taskman-jail-{}", crate::util::random_hex().unwrap());
        let short = Gone(std::env::temp_dir().join(name));
        std::fs::create_dir(&short.0).unwrap();
        let socket = short.0.join("agent.sock");
        let length = socket.as_os_str().len();
        assert!(length < 108, "{} is too long for a socket: set TMPDIR shorter", socket.display());
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let script = r#"
            for p in "$1" "$2" "$3" /run /home; do [ -e "$p" ] && echo "sees $p"; done
            echo "interfaces $(grep -c : /proc/net/dev)"
        "#;
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script, "sh"]).arg(&marker).arg(&host.home).arg(&socket);
        let (ok, out) = run_in(&host, &cmd, &[]);
        assert!(ok, "{out}");
        assert_eq!(out.trim(), "interfaces 1", "{out}");
        // No socket of any kind, by the seccomp filter: python3 makes one where it's here, and CI
        // has it.
        let python =
            ["/usr/bin/python3", "/bin/python3"].into_iter().find(|p| Path::new(p).is_file());
        assert!(python.is_some() || std::env::var_os("CI").is_none(), "CI should have python3");
        if let Some(python) = python {
            let mut cmd = Command::new(python);
            let script = concat!(
                "import socket\n",
                "try:\n socket.socket(socket.AF_UNIX)\n print('made')\n",
                "except OSError as e:\n print('refused', e.errno)",
            );
            cmd.args(["-I", "-c", script]);
            let (_, out) = run_in(&host, &cmd, &[]);
            assert_eq!(out.trim(), "refused 1", "{out}");
        }
        drop(listener);
    }

    /// A host command gets where programs are, starting with git's and bubblewrap's folders, the
    /// home folder it was given and the plain locale, and nothing else of this process's
    /// environment; it runs in the state folder.
    #[test]
    fn host_commands_get_a_cleared_environment_in_the_state_folder() {
        let env = stub_host().env();
        let path = &env.iter().find(|(k, _)| k == "PATH").unwrap().1;
        assert_eq!(path, "/opt/git/bin:/usr/bin:/usr/local/bin:/bin");
        assert_eq!(stub_host().command(Path::new("git")).get_program(), "/opt/git/bin/git");
        // Run for real: cargo sets CARGO_MANIFEST_DIR for the tests, and a host command hasn't it.
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some(), "not run by cargo");
        let host = Host {
            programs: Programs { git: "/bin/sh".into(), bwrap: "/bin/sh".into() },
            state: crate::store::state_dir(),
            home: "/home/elsewhere".into(),
        };
        let mut cmd = host.command(Path::new("/bin/sh"));
        cmd.args(["-c", "pwd -P; env"]);
        let o = crate::proc::run(&mut cmd, Duration::from_secs(10)).unwrap();
        let out = String::from_utf8_lossy(&o.stdout).to_string();
        let mut lines = out.lines();
        let state = std::fs::canonicalize(crate::store::state_dir()).unwrap();
        assert_eq!(lines.next(), Some(state.to_string_lossy().as_ref()));
        let mut names: Vec<&str> =
            lines.filter_map(|l| l.split_once('=').map(|(k, _)| k)).collect();
        names.sort_unstable();
        // The shell adds PWD (and SHLVL in some), and `proc::run` the variables that keep a
        // command from prompting; nothing of the test's.
        let added = ["PWD", "SHLVL", "_", "GIT_TERMINAL_PROMPT", "GH_PROMPT_DISABLED"];
        names.retain(|n| !added.contains(n) && *n != "SSH_ASKPASS_REQUIRE");
        assert_eq!(names, ["HOME", "LC_ALL", "PATH"], "{out}");
        assert!(out.contains("HOME=/home/elsewhere\n") && out.contains("LC_ALL=C\n"), "{out}");
    }

    /// Programs given on a command line must be absolute files.
    #[test]
    fn programs_given_must_be_absolute_files() {
        assert!(Programs::given(Path::new("git"), Path::new("/bin/sh")).is_err());
        assert!(Programs::given(Path::new("/nonexistent/git"), Path::new("/bin/sh")).is_err());
        assert!(Programs::given(Path::new("/bin/sh"), Path::new("/bin/sh")).is_ok());
    }

    /// The jail shows git's folders only under the system's, `/opt` and `/nix/store`: never the
    /// home or state folder, one that holds them, a place of temporary files or sockets, `/etc`
    /// or a drive.
    #[test]
    fn shows_no_private_or_shared_place() {
        let host = stub_host();
        for p in ["/", "/home", "/home/tester", "/home/tester/lib", "/home/tester/.local", "/tmp/x"]
        {
            assert!(!host.bindable(Path::new(p)), "{p}");
        }
        for p in ["/run/user/1000", "/dev/shm/x", "/var/tmp", "/proc/self", "/etc", "/mnt/c"] {
            assert!(!host.bindable(Path::new(p)), "{p}");
        }
        assert!(!host.bindable(Path::new("/home/linuxbrew/.linuxbrew/lib")));
        for p in ["/nix/store/abc-git/bin", "/opt/git/bin", "/usr/local/libexec/git-core"] {
            assert!(host.bindable(Path::new(p)), "{p}");
        }
    }

    /// The home and state folders are compared resolved too: a home reached through a link
    /// isn't shown by its real path. (Here the link leads to a system folder, which the jail would
    /// otherwise show.)
    #[test]
    fn compares_the_home_folder_resolved() {
        let root = crate::store::state_dir().join("jail-home");
        std::fs::create_dir_all(&root).unwrap();
        let home = root.join("home");
        std::os::unix::fs::symlink("/usr/share", &home).unwrap();
        let inside = Path::new("/usr/share/doc");
        assert!(stub_host().bindable(inside));
        let host = Host { home: home.clone(), ..stub_host() };
        assert!(!host.bindable(inside));
        let host = Host { state: home, ..stub_host() };
        assert!(!host.bindable(inside));
    }

    /// `quote` makes one shell word of any bytes: a quote of its own and bytes that aren't UTF-8
    /// come out as they went in, as `sh` reads them.
    #[test]
    fn quotes_any_bytes_as_one_shell_word() {
        assert_eq!(quote(b"it's"), b"'it'\\''s'".to_vec());
        let bytes = b"a b'c\xff$HOME\n".to_vec();
        let o = Command::new("/bin/sh")
            .arg("-c")
            .arg(OsStr::from_bytes(&[b"printf %s ".as_slice(), &quote(&bytes)].concat()))
            .output()
            .unwrap();
        assert_eq!(o.stdout, bytes);
    }

    /// What the seccomp filter `bytes` decides for a call `nr` from architecture `arch`.
    fn decide(bytes: &[u8], arch: u32, nr: u32) -> u32 {
        decide_with(bytes, arch, nr, 0)
    }

    /// What the seccomp filter `bytes` decides for a call `nr` from architecture `arch` with
    /// second argument `arg1`, run as the kernel runs it: the few instructions it's made of, each
    /// load from `struct seccomp_data` as a little-endian machine lays it out, jumps taken as they
    /// say.
    fn decide_with(bytes: &[u8], arch: u32, nr: u32, arg1: u64) -> u32 {
        let ins: Vec<(u16, u8, u8, u32)> = bytes
            .chunks(8)
            .map(|c| {
                let code = u16::from_ne_bytes([c[0], c[1]]);
                (code, c[2], c[3], u32::from_ne_bytes([c[4], c[5], c[6], c[7]]))
            })
            .collect();
        let (mut pc, mut acc) = (0, 0);
        loop {
            let (code, jt, jf, k) = ins[pc];
            pc += 1;
            match code {
                0x20 => {
                    acc = match k {
                        0 => nr,
                        4 => arch,
                        24 => u32::try_from(arg1 & 0xffff_ffff).unwrap(),
                        28 => u32::try_from(arg1 >> 32).unwrap(),
                        other => panic!("a load the filter shouldn't make: {other}"),
                    }
                }
                0x15 => pc += usize::from(if acc == k { jt } else { jf }),
                0x35 => pc += usize::from(if acc >= k { jt } else { jf }),
                0x45 => pc += usize::from(if acc & k != 0 { jt } else { jf }),
                0x06 => return k,
                other => panic!("an instruction the filter shouldn't have: {other:#x}"),
            }
        }
    }

    /// Run as the kernel runs it, the seccomp filter refuses socket, io_uring_setup and the
    /// keyring calls by libc's numbers, ends a call from another architecture or ABI, and allows
    /// the rest.
    #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
    #[test]
    fn the_seccomp_filter_refuses_the_calls_by_libcs_numbers() {
        let (arch, x32) = ARCH.unwrap();
        let bytes = seccomp_filter().unwrap();
        let (eperm, kill, allow) = (0x0005_0001, 0x8000_0000, 0x7fff_0000);
        for nr in [
            libc::SYS_socket,
            libc::SYS_io_uring_setup,
            libc::SYS_add_key,
            libc::SYS_request_key,
            libc::SYS_keyctl,
        ] {
            assert_eq!(decide(&bytes, arch, u32::try_from(nr).unwrap()), eperm, "{nr}");
        }
        for nr in [libc::SYS_read, libc::SYS_write, libc::SYS_openat, libc::SYS_execve] {
            assert_eq!(decide(&bytes, arch, u32::try_from(nr).unwrap()), allow, "{nr}");
        }
        assert_eq!(decide(&bytes, 0x4000_0003, 41), kill, "i386");
        if let Some(bit) = x32 {
            assert_eq!(decide(&bytes, arch, bit | 41), kill, "x32");
        }
    }

    /// Run as the kernel runs it, the CLI's filter fails an `ioctl` with EPERM when its request's
    /// low word is TIOCSTI or TIOCLINUX, whatever the high word holds, as the kernel truncates
    /// it; fails every call from another architecture or ABI; and allows the rest, sockets and
    /// other ioctls among them.
    #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
    #[test]
    fn the_clis_filter_keeps_the_terminal_from_being_typed_into() {
        let (arch, x32) = ARCH.unwrap();
        let bytes = cli_filter().unwrap();
        let (eperm, allow) = (0x0005_0001, 0x7fff_0000);
        let n = |nr: libc::c_long| u32::try_from(nr).unwrap();
        let ioctl = n(libc::SYS_ioctl);
        let (sti, console, winsz) =
            (request(libc::TIOCSTI), request(libc::TIOCLINUX), request(libc::TIOCSWINSZ));
        for req in [sti, console, sti | 1 << 32, console | 0xffff_ffff << 32] {
            assert_eq!(decide_with(&bytes, arch, ioctl, req), eperm, "{req:#x}");
        }
        for req in [winsz, 0, sti << 32, sti + 1] {
            assert_eq!(decide_with(&bytes, arch, ioctl, req), allow, "{req:#x}");
        }
        for nr in [libc::SYS_read, libc::SYS_write, libc::SYS_socket, libc::SYS_execve] {
            assert_eq!(decide_with(&bytes, arch, n(nr), sti), allow, "{nr}");
        }
        // i386's ioctl is 54, arm32's also 54.
        for other in [0x4000_0003, 0x4000_0028] {
            assert_eq!(decide_with(&bytes, other, 54, sti), eperm, "{other:#x}");
            assert_eq!(decide_with(&bytes, other, 3, 0), eperm, "{other:#x}");
        }
        if let Some(bit) = x32 {
            // x32's ioctl is 514.
            assert_eq!(decide_with(&bytes, arch, bit | 514, sti), eperm, "x32 ioctl");
            assert_eq!(decide_with(&bytes, arch, bit | n(libc::SYS_read), 0), eperm, "x32");
        }
        assert_eq!(bytes.len(), if x32.is_some() { 12 } else { 10 } * 8);
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]

        /// Any text gives only absolute paths that are words of it, and never panics.
        #[test]
        fn reads_only_absolute_words_from_any_ldd_output(text in "(\\PC|\t|\n| => |/){0,200}") {
            for p in loaded_from(&text) {
                proptest::prop_assert!(p.is_absolute());
                proptest::prop_assert!(text.contains(p.to_str().unwrap()));
            }
        }
    }

    /// A clone's `.git` is opened only as a folder of its own: a link, or a `gitdir:` file, would
    /// lead the jail elsewhere.
    #[test]
    fn opens_only_a_clone_git_folder_of_its_own() {
        let root = crate::store::state_dir().join("jail-gitdir");
        let (real, linked, file) = (root.join("real"), root.join("linked"), root.join("file"));
        for d in [&real, &linked, &file] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::create_dir(real.join(".git")).unwrap();
        std::os::unix::fs::symlink(real.join(".git"), linked.join(".git")).unwrap();
        std::fs::write(file.join(".git"), "gitdir: /elsewhere\n").unwrap();
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::metadata(&real).unwrap();
        assert_eq!(GitDir::open(&real).unwrap().root, (m.dev(), m.ino()));
        assert!(GitDir::open(&linked).is_err());
        assert!(GitDir::open(&file).is_err());
        assert!(GitDir::open(&root.join("missing")).is_err());
        // A clone folder that's itself a link isn't followed either.
        std::os::unix::fs::symlink(&real, root.join("via")).unwrap();
        assert!(GitDir::open(&root.join("via")).is_err());
    }

    /// `git` commits in `dir`, made with `init` first, with no configuration of anyone's.
    fn repository(host: &Host, dir: &Path, message: &str) {
        let run = |cmd: &mut Command| {
            let o = crate::proc::run(cmd, Duration::from_secs(10)).unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        };
        run(host.own_git().args(["init", "-q", "-b", "main"]).arg(dir));
        run(host
            .own_git()
            .arg("-C")
            .arg(dir)
            .args(["commit", "-q", "--allow-empty", "-m", message, "--author", "t <t@e>"])
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@e"));
    }

    /// git in a clone's jail reads its refs, and a link the session put in its refs to another
    /// repository's leads nowhere: what's behind it isn't read.
    #[cfg(target_os = "linux")]
    #[test]
    fn git_in_a_clone_reads_only_its_own_git_folder() {
        let Some(host) = require() else { return };
        let root = crate::store::state_dir().join("jail-clone");
        let (clone, secret) = (root.join("clone"), root.join("secret"));
        std::fs::create_dir_all(&secret).unwrap();
        repository(&host, &clone, "x");
        repository(&host, &secret, "x");
        std::fs::create_dir_all(clone.join(".git/refs/heads/peek")).unwrap();
        std::os::unix::fs::symlink(
            secret.join(".git/refs/heads"),
            clone.join(".git/refs/heads/peek/into"),
        )
        .unwrap();
        // Read from here, the link leads into the other repository.
        let mut cmd = host.own_git();
        cmd.arg("--git-dir").arg(clone.join(".git")).args(["for-each-ref", "--format=%(refname)"]);
        let here = crate::proc::run(&mut cmd, Duration::from_secs(10)).unwrap();
        assert!(String::from_utf8_lossy(&here.stdout).contains("peek/into/main"));
        let git_dir = GitDir::open(&clone).unwrap();
        let o = git_in_clone(
            &host,
            &git_dir,
            &["for-each-ref", "--format=%(refname)"],
            Duration::from_secs(10),
            None,
        )
        .unwrap();
        let refs = String::from_utf8_lossy(&o.stdout).to_string();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        assert!(refs.lines().any(|l| l == "refs/heads/main"), "{refs}");
        assert!(!refs.contains("peek/into/"), "read through the link: {refs}");
    }

    /// What git in the jail says of the clone is kept to a few KiB however much it says: a broken
    /// ref is a warning each, and a clone can hold millions. It runs to its end.
    #[cfg(target_os = "linux")]
    #[test]
    fn what_git_says_of_a_clone_is_kept_short() {
        let Some(host) = require() else { return };
        let clone = crate::store::state_dir().join("jail-noisy");
        repository(&host, &clone, "x");
        // 2000 warnings of about 50 bytes.
        for n in 0..2000 {
            std::fs::write(clone.join(format!(".git/refs/heads/eng-{n:05}")), "broken\n").unwrap();
        }
        let git_dir = GitDir::open(&clone).unwrap();
        let o = git_in_clone(&host, &git_dir, &["for-each-ref"], Duration::from_secs(60), None)
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        assert_eq!(o.stderr.len(), crate::proc::STDERR_KEPT);
        assert!(String::from_utf8_lossy(&o.stderr).starts_with("warning: ignoring broken ref"));
    }

    /// A `.git` swapped for a link to another repository after it was opened changes nothing: the
    /// jail shows the folder that was opened.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_git_folder_swapped_after_its_opened_isnt_followed() {
        let Some(host) = require() else { return };
        let root = crate::store::state_dir().join("jail-swap");
        let (clone, secret) = (root.join("clone"), root.join("secret"));
        repository(&host, &clone, "the clone's");
        repository(&host, &secret, "the secret's");
        let git_dir = GitDir::open(&clone).unwrap();
        std::fs::rename(clone.join(".git"), root.join("moved.git")).unwrap();
        std::os::unix::fs::symlink(secret.join(".git"), clone.join(".git")).unwrap();
        let o = git_in_clone(
            &host,
            &git_dir,
            &["log", "-1", "--format=%s"],
            Duration::from_secs(10),
            None,
        )
        .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "the clone's");
    }

    /// The clone's configuration can't run a program in the jail: its fsmonitor and pager are
    /// pinned off.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_clones_configuration_runs_no_program() {
        let Some(host) = require() else { return };
        let clone = crate::store::state_dir().join("jail-config");
        repository(&host, &clone, "x");
        let mut cmd = host.own_git();
        cmd.arg("--git-dir").arg(clone.join(".git")).args([
            "config",
            "core.fsmonitor",
            "/bin/false",
        ]);
        assert!(crate::proc::run(&mut cmd, Duration::from_secs(10)).unwrap().status.success());
        let git_dir = GitDir::open(&clone).unwrap();
        let o = git_in_clone(
            &host,
            &git_dir,
            &["config", "core.fsmonitor"],
            Duration::from_secs(10),
            None,
        )
        .unwrap();
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "false");
    }

    /// A fetch through `upload_pack`'s words gets the clone's commits: git runs them through its
    /// shell, with the descriptors kept open, whatever path it adds after them.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_fetch_through_the_jail_gets_the_clones_commits() {
        let Some(host) = require() else { return };
        let root = crate::store::state_dir().join("jail-fetch");
        let (clone, user) = (root.join("clone"), root.join("user"));
        repository(&host, &clone, "from the clone");
        repository(&host, &user, "the user's");
        let git_dir = GitDir::open(&clone).unwrap();
        let serving = upload_pack(&host, &git_dir).unwrap();
        let o = serving
            .run(Duration::from_secs(20), None, |words| {
                assert!(
                    words.as_bytes().starts_with(b"'/usr/bin/env' -i ")
                        || words.as_bytes().starts_with(b"'/bin/env' -i ")
                );
                fetch(&host, &user, words)
            })
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let mut log = host.own_git();
        log.arg("-C").arg(&user).args(["log", "-1", "--format=%s", "refs/taskman/import"]);
        let o = crate::proc::run(&mut log, Duration::from_secs(10)).unwrap();
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "from the clone");
    }

    /// A `git fetch` into `user` with `words` for `--upload-pack`, as taskman runs it: no tags
    /// and no `FETCH_HEAD`, so it opens no file of its own that its upload-pack could inherit.
    fn fetch(host: &Host, user: &Path, words: &OsStr) -> Command {
        let mut cmd = host.own_git();
        cmd.arg("-C").arg(user).args(["fetch", "-q", "--no-tags", "--no-write-fetch-head"]);
        cmd.arg("--upload-pack").arg(words);
        cmd.arg("/nonexistent/its/path").arg("refs/heads/main:refs/taskman/import");
        cmd
    }

    /// A descriptor of this process's that isn't close-on-exec, as a library might leave one:
    /// closed when it's dropped.
    fn leaked() -> OwnedFd {
        use std::os::fd::FromRawFd;
        let file = std::fs::File::open("/dev/null").unwrap();
        // SAFETY: dup of an open descriptor; the copy is this process's, without close-on-exec.
        let fd = unsafe { libc::dup(file.as_raw_fd()) };
        assert!(fd >= 0);
        // SAFETY: dup succeeded, so `fd` is open and owned here alone.
        unsafe { OwnedFd::from_raw_fd(fd) }
    }

    /// A jail run as taskman runs it, with a clone's `.git` bound by descriptor and a descriptor
    /// of this process's left open, passes the readiness check's own test: no descriptor but the
    /// standard three, the seccomp filter on, no capabilities, no further user namespace.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_jail_holds_only_its_standard_descriptors() {
        let Some(host) = require() else { return };
        let clone = crate::store::state_dir().join("jail-fds");
        repository(&host, &clone, "x");
        let git_dir = GitDir::open(&clone).unwrap();
        let leak = leaked();
        let cmd = isolation_check(Path::new("/nonexistent/marker"), &host.home).unwrap();
        let (ok, out) = run_in(&host, &cmd, &[(&git_dir, GIT_DIR)]);
        drop(leak);
        assert!(ok, "{out}");
        assert_eq!(out.trim(), "taskman-jail");
    }

    /// What the readiness check's shell says outside any jail, with the drives given and `env`.
    #[cfg(target_os = "linux")]
    fn check_outside(drives: &[PathBuf], env: &[(&str, &OsStr)], wrap: &[&str]) -> String {
        let cmd =
            isolation_check_with(Path::new("/nonexistent/marker"), Path::new("/"), drives).unwrap();
        let mut run = Command::new(wrap.first().copied().unwrap_or("/bin/sh"));
        run.args(wrap.iter().skip(1));
        if !wrap.is_empty() {
            run.arg(cmd.get_program());
        }
        run.args(cmd.get_args());
        for (k, v) in cmd.get_envs() {
            run.env(k, v.unwrap_or_default());
        }
        for (k, v) in env {
            run.env(k, v);
        }
        let o = crate::proc::run(&mut run, Duration::from_secs(10)).unwrap();
        String::from_utf8_lossy(&o.stdout).to_string()
    }

    /// The readiness check looks for each drive it's given, refuses without `unshare` to check
    /// user namespaces with, and sees capabilities, as in a user namespace of its own.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_isolation_check_says_each_reason() {
        let drive = crate::store::state_dir().join("jail-drive");
        std::fs::create_dir_all(&drive).unwrap();
        let out = check_outside(std::slice::from_ref(&drive), &[], &[]);
        assert!(out.contains(&format!("can see {}", drive.display())), "{out}");
        // A PATH with all the shell needs but unshare.
        let bin = crate::store::state_dir().join("jail-no-unshare");
        std::fs::create_dir_all(&bin).unwrap();
        let path = std::env::var_os("PATH").unwrap_or_default();
        for tool in ["sed", "grep", "readlink"] {
            let found = crate::sandbox::resolve(tool, &path).expect(tool);
            std::os::unix::fs::symlink(found, bin.join(tool)).unwrap();
        }
        let out = check_outside(&[], &[("PATH", bin.as_os_str())], &[]);
        assert!(out.contains("can't check user namespaces"), "{out}");
        let root = Command::new("unshare").args(["-U", "-r", "true"]).output();
        if root.is_ok_and(|o| o.status.success()) {
            let out = check_outside(&[], &[], &["unshare", "-U", "-r"]);
            assert!(out.contains("has capabilities"), "{out}");
        } else {
            eprintln!("not checked: no user namespace can be made here");
        }
    }

    /// A home or state folder in the system's folders, which the jail shows whole, is refused
    /// before anything runs.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_home_or_state_in_the_system_folders_is_refused() {
        let Some(host) = stand_in("bwrap-system", "--ro-bind-fd --add-seccomp-fd --disable-userns")
        else {
            return;
        };
        let stamps = Stamps::of(&host.programs).unwrap();
        let until = Instant::now() + PROBE_LIMIT;
        for h in [
            Host { state: "/usr/share/taskman-none".into(), ..host.clone() },
            Host { home: "/usr/lib".into(), ..host.clone() },
        ] {
            let why = probe(&h, stamps.clone(), until).err().unwrap();
            assert!(why.contains("in the system's folders"), "{why}");
        }
    }

    /// The same through a real fetch: the shell `git fetch` runs the words through, bubblewrap
    /// and the jail hold nothing but what they're given, whatever this process left open.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_fetchs_jail_holds_only_its_standard_descriptors() {
        let Some(host) = require() else { return };
        let root = crate::store::state_dir().join("jail-fetch-fds");
        let (clone, user) = (root.join("clone"), root.join("user"));
        repository(&host, &clone, "x");
        repository(&host, &user, "x");
        let git_dir = GitDir::open(&clone).unwrap();
        let script = format!("exec >&2\n{ISOLATED}");
        let command: [&OsStr; 6] = [
            "/bin/sh".as_ref(),
            "-c".as_ref(),
            script.as_ref(),
            "sh".as_ref(),
            "/nonexistent/marker".as_ref(),
            host.home.as_os_str(),
        ];
        let leak = leaked();
        let serving = serve(&host, &git_dir, &command).unwrap();
        let o =
            serving.run(Duration::from_secs(20), None, |words| fetch(&host, &user, words)).unwrap();
        drop(leak);
        // The fetch fails, as the shell speaks no protocol; what it found is on git's stderr.
        let err = String::from_utf8_lossy(&o.stderr).to_string();
        assert!(err.contains("taskman-jail"), "{err}");
        for found in ["holds descriptor", "can see", "has ", "can make"] {
            assert!(!err.contains(found), "{err}");
        }
    }

    /// A fetch reads no configuration of the user's: a trace target in the home folder's
    /// `.gitconfig` would be a file git opens without close-on-exec, which the jail would hold.
    /// The planted file transport refusal shows the configuration isn't read at all, whatever the
    /// trace variables do.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_fetch_reads_no_configuration_of_the_users() {
        let Some(host) = require() else { return };
        let root = crate::store::state_dir().join("jail-fetch-trace");
        let (clone, user, home) = (root.join("clone"), root.join("user"), root.join("home"));
        repository(&host, &clone, "x");
        repository(&host, &user, "x");
        std::fs::create_dir_all(&home).unwrap();
        let trace = root.join("trace.json");
        let config = format!(
            "[trace2]\n\teventTarget = {}\n[protocol \"file\"]\n\tallow = never\n",
            trace.display()
        );
        std::fs::write(home.join(".gitconfig"), config).unwrap();
        let host = Host { home, ..host };
        assert_eq!(missing(&host), None);
        // The planted target and refusal work for a git that reads the user's configuration.
        let mut plain = host.command(Path::new("git"));
        plain.arg("-C").arg(&user).arg("fetch").arg(&clone);
        let o = crate::proc::run(&mut plain, Duration::from_secs(10)).unwrap();
        assert!(trace.exists(), "the planted trace target wasn't used");
        let refused = String::from_utf8_lossy(&o.stderr);
        assert!(!o.status.success() && refused.contains("not allowed"), "{refused}");
        std::fs::remove_file(&trace).unwrap();
        let git_dir = GitDir::open(&clone).unwrap();
        let script = format!("exec >&2\n{ISOLATED}");
        let command: [&OsStr; 6] = [
            "/bin/sh".as_ref(),
            "-c".as_ref(),
            script.as_ref(),
            "sh".as_ref(),
            "/nonexistent/marker".as_ref(),
            host.home.as_os_str(),
        ];
        let serving = serve(&host, &git_dir, &command).unwrap();
        let o = serving
            .run(Duration::from_secs(20), None, |words| {
                // A git that would read the user's configuration, but for `run`.
                let mut cmd = host.command(Path::new("git"));
                cmd.arg("-C").arg(&user).args(["fetch", "-q", "--upload-pack"]).arg(words);
                cmd.arg("/nonexistent/its/path");
                cmd
            })
            .unwrap();
        let err = String::from_utf8_lossy(&o.stderr).to_string();
        assert!(err.contains("taskman-jail") && !err.contains("holds descriptor"), "{err}");
        assert!(!trace.exists(), "the fetch read the user's configuration");
    }

    /// A stand-in for bubblewrap at `name` in the state folder: its help lists `help`, and it
    /// runs what follows `--` as it is, isolating nothing. None without a git the probe can use,
    /// which CI has. Written by a shell of its own: a file this process held open for writing
    /// could be inherited by another test's child for a moment, and couldn't be run meanwhile.
    fn stand_in(name: &str, help: &str) -> Option<Host> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let git =
            crate::sandbox::resolve("git", &path).filter(|g| !g.starts_with(passwd_home_or_root()));
        let Some(git) = git else {
            assert!(std::env::var_os("CI").is_none(), "CI should have a system git");
            eprintln!("skipped: no git outside the home folder");
            return None;
        };
        let state = crate::store::state_dir();
        std::fs::create_dir_all(&state).unwrap();
        let bwrap = state.join(name);
        let script = format!(
            "#!/bin/sh\n[ \"$1\" = --help ] && {{ echo '{help}'; exit 0; }}\n\
             while [ \"$1\" != -- ]; do shift; done\nshift\nexec \"$@\"\n"
        );
        let mut write = Command::new("/bin/sh");
        write.args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"]).arg(&bwrap);
        let o =
            crate::proc::run_with_input(&mut write, script.into_bytes(), Duration::from_secs(10))
                .unwrap();
        assert!(o.status.success());
        Some(Host { programs: Programs { git, bwrap }, state, home: "/home/tester".into() })
    }

    fn passwd_home_or_root() -> PathBuf {
        crate::util::passwd_home().unwrap_or_else(|_| "/".into())
    }

    /// A bubblewrap that takes the options but runs commands without isolating them fails the
    /// readiness check, as does one whose help lacks an option the jail needs: no version is
    /// asked.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_bubblewrap_that_doesnt_isolate_fails_the_check() {
        let all = "--ro-bind-fd --add-seccomp-fd --disable-userns";
        let Some(host) = stand_in("bwrap-open", all) else { return };
        let why = missing(&host).expect("a stand-in passed the check");
        assert!(why.starts_with("bubblewrap ran a command without isolating it"), "{why}");
        // Each of the checks fires: the stand-in keeps the descriptors it's given, shares this
        // process's namespaces and seccomp filters, and the user namespaces this machine allows.
        for reason in ["can see", "holds descriptor", "has no seccomp filter"] {
            assert!(why.contains(reason), "no {reason:?} in {why}");
        }
        for n in NAMESPACES {
            assert!(why.contains(&format!("shares taskman's {n} namespace")), "{n}: {why}");
        }
        let unshare = Command::new("unshare").args(["-U", "true"]).output();
        if unshare.is_ok_and(|o| o.status.success()) {
            assert!(why.contains("can make a user namespace"), "{why}");
        }
        let Some(host) = stand_in("bwrap-old", "--add-seccomp-fd --disable-userns") else {
            return;
        };
        let why = missing(&host).expect("a stand-in passed the check");
        assert!(why.contains("lacks --ro-bind-fd") && why.contains("0.10 or later"), "{why}");
        assert!(!host.state.join(READY_FILE).exists(), "a failed check was noted");
    }

    /// On Linux the jail runs this machine's git, as taskman checks it before any sandboxed start,
    /// leaves no scratch repository behind, and a later check, as a hook's in a process of its
    /// own, takes the noted one: no probe runs for it. A note that no longer holds is checked
    /// again.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_jail_runs_this_machines_git_and_is_noted() {
        let probes = || PROBES.with(std::cell::Cell::get);
        let Some(host) = require() else { return };
        let noted = host.state.join(READY_FILE);
        assert!(noted.is_file(), "not noted");
        let left: Vec<_> = std::fs::read_dir(&host.state)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("jail-check"))
            .collect();
        assert!(left.is_empty(), "a scratch repository left: {left:?}");
        let read =
            || -> Vec<Ready> { serde_json::from_slice(&std::fs::read(&noted).unwrap()).unwrap() };
        let rewrite = |change: &dyn Fn(&mut Ready)| {
            let mut list = read();
            change(&mut list[0]);
            std::fs::write(&noted, serde_json::to_vec(&list).unwrap()).unwrap();
            keep(&host, None);
        };
        // As a new process would find it: nothing in this one.
        keep(&host, None);
        let before = probes();
        assert_eq!(missing(&host), None);
        assert_eq!(probes(), before, "checked again");
        // A library folder it shows, gone (a library upgraded): checked again.
        rewrite(&|r| r.binds.push(PathBuf::from("/nonexistent/Cellar/pcre2/10.0/lib")));
        assert_eq!(missing(&host), None);
        assert_eq!(probes(), before + 1, "the stale note was taken");
        // One that would show the home folder, whoever wrote it: checked again.
        let home = host.home.clone();
        rewrite(&|r| r.binds.push(home.clone()));
        assert_eq!(missing(&host), None);
        assert_eq!(probes(), before + 2, "a note showing the home folder was taken");
        assert!(!read()[0].binds.contains(&host.home));
        // One that climbs out of a system folder, or a link that leads out of one: checked again.
        let climbs = Path::new("/usr/..").join(host.home.strip_prefix("/").unwrap());
        rewrite(&|r| r.binds.push(climbs.clone()));
        assert_eq!(missing(&host), None);
        assert_eq!(probes(), before + 3, "a note climbing out of /usr was taken");
        let mut expected = before + 3;
        let link = std::fs::read_dir("/usr/lib")
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.is_symlink() && p.is_dir() && std::fs::canonicalize(p).is_ok());
        if let Some(link) = link {
            rewrite(&|r| r.binds.push(link.clone()));
            assert_eq!(missing(&host), None);
            expected += 1;
            assert_eq!(probes(), expected, "a note through a link was taken");
        } else {
            eprintln!("not checked: no folder in /usr/lib here is a link to another");
        }
        // A different git (an upgrade) is checked again.
        rewrite(&|r| r.stamps.git.2 -= 1);
        assert_eq!(missing(&host), None);
        assert_eq!(probes(), expected + 1, "the old git's note was taken");
        assert_eq!(read().len(), 1, "{:?}", read());
    }

    /// Two checks at once both work: each has its own scratch repository.
    #[cfg(target_os = "linux")]
    #[test]
    fn two_probes_at_once_both_work() {
        let Some(host) = require() else { return };
        let stamps = Stamps::of(&host.programs).unwrap();
        let results: Vec<Result<Ready, String>> = std::thread::scope(|s| {
            let runs: Vec<_> = (0..2)
                .map(|_| {
                    let (host, stamps) = (host.clone(), stamps.clone());
                    s.spawn(move || probe(&host, stamps, Instant::now() + PROBE_LIMIT))
                })
                .collect();
            runs.into_iter().map(|r| r.join().unwrap()).collect()
        });
        for r in results {
            assert!(r.is_ok(), "{r:?}");
        }
    }

    /// The jail's check in a process that inherited git's variables for a repository with staged
    /// changes (as one a git hook starts does) leaves that repository as it was, byte for byte:
    /// run in a child test process with them set.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_check_leaves_an_inherited_repository_alone() {
        let Some(host) = require() else { return };
        let fixture = crate::store::state_dir().join("jail-inherited");
        repository(&host, &fixture, "x");
        std::fs::write(fixture.join("staged.txt"), "staged").unwrap();
        let mut add = host.own_git();
        add.arg("-C").arg(&fixture).args(["add", "staged.txt"]);
        assert!(crate::proc::run(&mut add, Duration::from_secs(10)).unwrap().status.success());
        let snapshot = || {
            let mut files: Vec<(PathBuf, Vec<u8>)> = Vec::new();
            let mut stack = vec![fixture.clone()];
            while let Some(d) = stack.pop() {
                for e in std::fs::read_dir(&d).unwrap().flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else {
                        files.push((p.clone(), std::fs::read(&p).unwrap()));
                    }
                }
            }
            files.sort();
            files
        };
        let before = snapshot();
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args(["jail::tests::check_in_a_child", "--exact", "--ignored", "--test-threads=1"])
            .env("TASKMAN_TEST_JAIL_CHILD", "1")
            .env("GIT_DIR", fixture.join(".git"))
            .env("GIT_WORK_TREE", &fixture)
            .env("GIT_INDEX_FILE", fixture.join(".git/index"));
        let o = crate::proc::run(&mut child, Duration::from_secs(60)).unwrap();
        let out = String::from_utf8_lossy(&o.stdout).to_string();
        assert!(o.status.success() && out.contains("1 passed"), "{out}");
        assert!(before == snapshot(), "the inherited repository changed");
    }

    /// The child of `the_check_leaves_an_inherited_repository_alone`: a check from nothing.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "run by the_check_leaves_an_inherited_repository_alone"]
    fn check_in_a_child() {
        assert!(std::env::var_os("TASKMAN_TEST_JAIL_CHILD").is_some(), "run on its own");
        let Some(host) = require() else { return };
        let stamps = Stamps::of(&host.programs).unwrap();
        assert!(probe(&host, stamps, Instant::now() + PROBE_LIMIT).is_ok());
    }

    /// The seccomp filter is whole instructions, and each jump lands inside the program.
    #[test]
    fn the_seccomp_filter_is_well_formed() {
        let Some(bytes) = seccomp_filter() else { return };
        assert_eq!(bytes.len() % 8, 0);
        let n = bytes.len() / 8;
        for (i, ins) in bytes.chunks(8).enumerate() {
            let (jt, jf) = (ins[2] as usize, ins[3] as usize);
            assert!(i + 1 + jt.max(jf) < n || (jt == 0 && jf == 0), "instruction {i}");
        }
    }

    /// git and bubblewrap planted in a clone, first on PATH, through a link to its folder too,
    /// are passed over for the machine's own; one that resolves into the clone is refused.
    #[test]
    fn no_program_is_found_in_a_clone() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::var_os("PATH").unwrap_or_default();
        let own = match Programs::find(&path) {
            Ok(own) => own,
            Err(why) if std::env::var_os("CI").is_some() => panic!("CI should have them: {why}"),
            Err(why) => return eprintln!("skipped: needs git and bubblewrap on PATH ({why})"),
        };
        let root = crate::store::scratch::dir().join("jail-planted");
        let (clone, bin) = (root.join("clone"), root.join("clone/bin"));
        std::fs::create_dir_all(&bin).unwrap();
        for name in ["git", "bwrap"] {
            std::fs::write(bin.join(name), "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(bin.join(name), PermissionsExt::from_mode(0o755)).unwrap();
        }
        std::os::unix::fs::symlink(&bin, root.join("link")).unwrap();
        let first = |dirs: &[PathBuf]| {
            let mut all = dirs.to_vec();
            all.extend(std::env::split_paths(&path));
            std::env::join_paths(all).unwrap()
        };
        // Found there with nothing passed over, as the control.
        let planted = std::fs::canonicalize(bin.join("git")).unwrap();
        assert_eq!(Programs::find(&first(std::slice::from_ref(&bin))).unwrap().git, planted);
        let writable = [clone.clone()];
        for dirs in [vec![bin.clone()], vec![root.join("link")]] {
            assert_eq!(Programs::find_apart(&first(&dirs), &writable).unwrap(), own);
        }
        // Found outside, through a link into the clone.
        let outside = root.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        for name in ["git", "bwrap"] {
            std::os::unix::fs::symlink(bin.join(name), outside.join(name)).unwrap();
        }
        let why = Programs::find_apart(&first(&[outside]), &writable).unwrap_err();
        assert!(why.contains("a sandboxed session can write"), "{why}");
    }
}
