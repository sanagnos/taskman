//! What taskman learns of a process that isn't its child: whether it's there, whether it's still
//! the same one, what it was started with and its environment; and of its own, how long ago it
//! started. The one place that reads them differently by operating system: /proc on Linux,
//! `proc_pidinfo` and sysctl's `KERN_PROCARGS2` on macOS. What can't be read is `Read::Unknown`,
//! never taken for an answer: callers decide what unknown means where acting on a wrong guess
//! would kill or abandon something. Another user's process is `Read::Foreign`, whatever can be
//! read of it, as taskman's own processes are this user's; on macOS only its start time says so,
//! and only root could read more of it. This file uses nothing of taskman's own, so its macOS half
//! can be checked on its own.
//!
//! On macOS, the environment of a process the system restricts (a platform binary's, Apple's own,
//! under System Integrity Protection) reads as empty: the kernel gives only its words.

use std::time::Duration;

/// What reading a process gave.
#[derive(Debug, PartialEq, Eq)]
pub enum Read<T> {
    /// There's no process with the pid, or only a zombie of it (whose words and environment read
    /// as empty on Linux instead).
    Gone,
    Got(T),
    /// The process is another user's.
    Foreign,
    /// There's a process of this user's with the pid, but it couldn't be read.
    Unknown,
}

/// The words of a command line or the entries of an environment, as the process got them.
pub type Words = Vec<Vec<u8>>;

/// When a process started, as its system gives it: compared with a later reading, it tells a pid
/// used again from the same process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started(String);

impl std::fmt::Display for Started {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
impl Started {
    /// A start time of `text`, for tests.
    pub fn at(text: &str) -> Self {
        Self(text.into())
    }
}

/// Whether process `pid` exists: `kill(pid, 0)` finds it, ours or another user's (EPERM). A zombie
/// counts.
pub fn alive(pid: i32) -> bool {
    // 0 and below would name a group of processes, not one.
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 only checks that the process exists; nothing is sent, no memory is involved.
    let found = unsafe { libc::kill(pid, 0) } == 0;
    found || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// For a reading that failed: `Gone` when there's no process, `Foreign` when it's another user's
/// (EPERM), else `Unknown`.
fn failed<T>(pid: i32) -> Read<T> {
    // SAFETY: signal 0 only checks that the process exists; nothing is sent, no memory is involved.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return Read::Unknown;
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::EPERM) => Read::Foreign,
        Some(libc::ESRCH) => Read::Gone,
        _ => Read::Unknown,
    }
}

/// Whether `uid` is this process's user.
fn mine(uid: libc::uid_t) -> bool {
    // SAFETY: getuid reads no memory and can't fail.
    uid == unsafe { libc::getuid() }
}

/// When process `pid` started; `Gone` for a zombie too.
pub fn started(pid: i32) -> Read<Started> {
    if pid <= 0 {
        return Read::Gone;
    }
    imp::started(pid)
}

/// The process that started `pid`, or that took it over when that one ended; None when it can't be
/// read.
pub fn parent(pid: i32) -> Option<i32> {
    imp::parent(pid)
}

/// How long ago this process started, by its system's record of the start: the time it took to
/// load and reach `main` is in it, which a clock read from `main` misses. None when it can't be
/// read.
pub fn own_age() -> Option<Duration> {
    imp::own_age()
}

/// The words process `pid` was started with.
pub fn args(pid: i32) -> Read<Words> {
    if pid <= 0 {
        return Read::Gone;
    }
    imp::args(pid)
}

/// The environment process `pid` was started with, as `NAME=value` entries.
pub fn environment(pid: i32) -> Read<Words> {
    if pid <= 0 {
        return Read::Gone;
    }
    imp::environment(pid)
}

/// NUL-separated words, the last one's NUL left off or not, as /proc's `cmdline` and `environ` hold
/// them.
#[cfg_attr(
    all(not(target_os = "linux"), not(test)),
    expect(dead_code, reason = "Linux reads /proc; tested everywhere")
)]
pub fn nul_words(bytes: &[u8]) -> Words {
    let bytes = bytes.strip_suffix(&[0]).unwrap_or(bytes);
    if bytes.is_empty() {
        return Vec::new();
    }
    bytes.split(|&b| b == 0).map(<[u8]>::to_vec).collect()
}

/// What /proc/PID/stat (`text`) says of a process: its state letter and start time
/// (proc_pid_stat(5): fields 3 and 22, after the command in parentheses, which may hold anything).
#[cfg_attr(
    all(not(target_os = "linux"), not(test)),
    expect(dead_code, reason = "Linux reads /proc; tested everywhere")
)]
pub fn stat_fields(text: &str) -> Option<(char, &str)> {
    let rest = &text[text.rfind(')')? + 1..];
    let mut fields = rest.split_whitespace();
    let state = fields.next()?.chars().next()?;
    Some((state, fields.nth(18)?))
}

/// The parent's pid in /proc/PID/stat (`text`): field 4, after the state.
#[cfg_attr(
    all(not(target_os = "linux"), not(test)),
    expect(dead_code, reason = "Linux reads /proc; tested everywhere")
)]
pub fn stat_parent(text: &str) -> Option<i32> {
    text[text.rfind(')')? + 1..].split_whitespace().nth(1)?.parse().ok()
}

/// How long before `now`, the time since boot, a process started whose /proc/PID/stat start time
/// is `ticks`, in clock ticks since boot, `hz` to a second. None for a start after `now`.
#[cfg_attr(
    all(not(target_os = "linux"), not(test)),
    expect(dead_code, reason = "Linux reads /proc; tested everywhere")
)]
pub fn age_since_boot(ticks: &str, hz: libc::c_long, now: Duration) -> Option<Duration> {
    let (ticks, hz) = (ticks.parse::<u64>().ok()?, u64::try_from(hz).ok().filter(|&hz| hz > 0)?);
    let start = Duration::from_secs(ticks / hz)
        + Duration::from_secs(ticks % hz) / u32::try_from(hz).ok()?;
    now.checked_sub(start)
}

/// What sysctl's `KERN_PROCARGS2` gives for a process (`buf`, as much as it wrote): its words and
/// its environment. The layout, from xnu's `sysctl_procargsx` and what `ps` reads: the number of
/// words as a native int, the program's path, NULs up to the first word, the words, then the
/// environment, each ending with a NUL, the environment ending at an empty entry or the buffer's
/// end. The kernel's own strings (`ptr_munge=` and the like) follow it, and may read as entries
/// too, so callers look for an entry by its name. None for a buffer that doesn't hold that many
/// words. An empty first word reads as the padding after the path, as it does for `ps`.
#[cfg_attr(
    all(not(target_os = "macos"), not(test)),
    expect(dead_code, reason = "macOS reads it; tested everywhere")
)]
pub fn procargs2(buf: &[u8]) -> Option<(Words, Words)> {
    let size = std::mem::size_of::<libc::c_int>();
    let argc = libc::c_int::from_ne_bytes(buf.get(..size)?.try_into().ok()?);
    let argc = usize::try_from(argc).ok()?;
    let mut rest = &buf[size..];
    // The program's path, then the NULs after it.
    let path_end = rest.iter().position(|&b| b == 0)?;
    rest = &rest[path_end..];
    let first = rest.iter().position(|&b| b != 0).unwrap_or(rest.len());
    rest = &rest[first..];
    let mut entries = rest.split(|&b| b == 0);
    let mut args = Vec::with_capacity(argc.min(256));
    for _ in 0..argc {
        args.push(entries.next()?.to_vec());
    }
    // Each word ended with a NUL: one not ended is the buffer cut short.
    let consumed: usize = args.iter().map(|a| a.len() + 1).sum();
    if consumed > rest.len() {
        return None;
    }
    let env = rest[consumed..]
        .split(|&b| b == 0)
        .take_while(|e| !e.is_empty())
        .map(<[u8]>::to_vec)
        .collect();
    Some((args, env))
}

#[cfg(target_os = "linux")]
mod imp {
    use super::{
        Read, Started, Words, age_since_boot, failed, mine, nul_words, stat_fields, stat_parent,
    };
    use std::os::unix::fs::MetadataExt;
    use std::time::Duration;

    /// /proc's start times count from boot, suspends included, as `CLOCK_BOOTTIME` does.
    pub fn own_age() -> Option<Duration> {
        let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
        let (_, start) = stat_fields(&stat)?;
        // SAFETY: sysconf reads no memory of ours.
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: clock_gettime writes only the timespec it's given, which is ours.
        if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &raw mut now) } != 0 {
            return None;
        }
        let now = Duration::new(u64::try_from(now.tv_sec).ok()?, u32::try_from(now.tv_nsec).ok()?);
        age_since_boot(start, hz, now)
    }

    /// /proc/PID/`name`, or what the failure to read it means: another user's process is
    /// `Foreign` whatever /proc shows of it.
    fn proc_file<T>(pid: i32, name: &str) -> Result<Vec<u8>, Read<T>> {
        let owner = std::fs::metadata(format!("/proc/{pid}")).map(|m| m.uid());
        if owner.is_ok_and(|uid| !mine(uid)) {
            return Err(Read::Foreign);
        }
        std::fs::read(format!("/proc/{pid}/{name}")).map_err(|_| failed(pid))
    }

    pub fn started(pid: i32) -> Read<Started> {
        let bytes = match proc_file(pid, "stat") {
            Ok(bytes) => bytes,
            Err(read) => return read,
        };
        match stat_fields(&String::from_utf8_lossy(&bytes)) {
            Some(('Z' | 'X', _)) => Read::Gone,
            Some((_, start)) => Read::Got(Started(start.to_string())),
            None => Read::Unknown,
        }
    }

    pub fn parent(pid: i32) -> Option<i32> {
        stat_parent(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
    }

    pub fn args(pid: i32) -> Read<Words> {
        match proc_file(pid, "cmdline") {
            Ok(bytes) => Read::Got(nul_words(&bytes)),
            Err(read) => read,
        }
    }

    pub fn environment(pid: i32) -> Read<Words> {
        match proc_file(pid, "environ") {
            Ok(bytes) => Read::Got(nul_words(&bytes)),
            Err(read) => read,
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::{Read, Started, Words, failed, mine, procargs2};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    /// What proc_pidinfo says of `pid`. A non-zero `arg` has it find a zombie too (xnu's
    /// `proc_pidinfo`: `findzomb`); with 0 it fails on one.
    fn bsd_info(pid: i32) -> Option<libc::proc_bsdinfo> {
        // SAFETY: a struct of integers, which proc_pidinfo fills in.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
        // SAFETY: proc_pidinfo writes at most `size` bytes to `info`, which is that big.
        let wrote = unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 1, (&raw mut info).cast(), size)
        };
        (wrote == size).then_some(info)
    }

    /// The start time is the wall clock's, so a step of the clock since moves it.
    pub fn own_age() -> Option<Duration> {
        // SAFETY: getpid reads no memory and can't fail.
        let info = bsd_info(unsafe { libc::getpid() })?;
        let usec = Some(info.pbi_start_tvusec).filter(|&u| u < 1_000_000)?;
        let since_epoch = Duration::from_secs(info.pbi_start_tvsec) + Duration::from_micros(usec);
        let start = UNIX_EPOCH.checked_add(since_epoch)?;
        SystemTime::now().duration_since(start).ok()
    }

    /// A zombie reads as `Gone`; with an `arg` of 0 proc_pidinfo would fail on one, which `kill`
    /// finds, and it would read as unknown.
    pub fn started(pid: i32) -> Read<Started> {
        let Some(info) = bsd_info(pid) else { return failed(pid) };
        if info.pbi_status == libc::SZOMB {
            return Read::Gone;
        }
        if !mine(info.pbi_uid) {
            return Read::Foreign;
        }
        Read::Got(Started(format!("{}.{:06}", info.pbi_start_tvsec, info.pbi_start_tvusec)))
    }

    pub fn parent(pid: i32) -> Option<i32> {
        i32::try_from(bsd_info(pid)?.pbi_ppid).ok()
    }

    /// What `KERN_PROCARGS2` gives for `pid`: its words and environment. Only for a process of
    /// this user's (or for root); a zombie gives nothing. When it fails, `started` says why: no
    /// process, a zombie, another user's.
    fn procargs(pid: i32) -> Read<(Words, Words)> {
        let mut argmax: libc::c_int = 0;
        let mut size = std::mem::size_of::<libc::c_int>();
        let mut name = [libc::CTL_KERN, libc::KERN_ARGMAX];
        // SAFETY: sysctl writes at most `size` bytes to `argmax`, which is that big.
        let rc = unsafe {
            libc::sysctl(
                name.as_mut_ptr(),
                2,
                (&raw mut argmax).cast(),
                &raw mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        let Ok(argmax) = usize::try_from(argmax) else { return Read::Unknown };
        if rc != 0 || argmax == 0 {
            return Read::Unknown;
        }
        let mut buf = vec![0u8; argmax];
        let mut size = buf.len();
        let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        // SAFETY: sysctl writes at most `size` bytes to `buf`, which is that big, and sets `size`
        // to what it wrote.
        let rc = unsafe {
            libc::sysctl(
                name.as_mut_ptr(),
                3,
                buf.as_mut_ptr().cast(),
                &raw mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 {
            return match started(pid) {
                Read::Gone => Read::Gone,
                Read::Foreign => Read::Foreign,
                Read::Got(_) | Read::Unknown => Read::Unknown,
            };
        }
        // A process whose words and environment fill the buffer: past it, the kernel gives the
        // end of them rather than the start, so what's there may not be read as it's laid out.
        if size >= buf.len() {
            return Read::Unknown;
        }
        match procargs2(&buf[..size]) {
            Some(read) => Read::Got(read),
            None => Read::Unknown,
        }
    }

    pub fn args(pid: i32) -> Read<Words> {
        match procargs(pid) {
            Read::Got((args, _)) => Read::Got(args),
            Read::Gone => Read::Gone,
            Read::Foreign => Read::Foreign,
            Read::Unknown => Read::Unknown,
        }
    }

    pub fn environment(pid: i32) -> Read<Words> {
        match procargs(pid) {
            Read::Got((_, env)) => Read::Got(env),
            Read::Gone => Read::Gone,
            Read::Foreign => Read::Foreign,
            Read::Unknown => Read::Unknown,
        }
    }
}

/// Elsewhere nothing is read: only whether a process is there.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod imp {
    use super::{Read, Started, Words, failed};

    pub fn own_age() -> Option<std::time::Duration> {
        None
    }

    pub fn started(pid: i32) -> Read<Started> {
        failed(pid)
    }

    pub fn parent(_: i32) -> Option<i32> {
        None
    }

    pub fn args(pid: i32) -> Read<Words> {
        failed(pid)
    }

    pub fn environment(pid: i32) -> Read<Words> {
        failed(pid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn a_process_has_the_parent_its_stat_says() {
        assert_eq!(stat_parent("4242 (task man) 7) S 17 4242 4242 0"), Some(17));
        for bad in ["", "4242 (a) S", "4242 (a) S x"] {
            assert_eq!(stat_parent(bad), None, "{bad}");
        }
        // SAFETY: getppid takes nothing, touches no memory and can't fail.
        let ours = unsafe { libc::getppid() };
        assert_eq!(parent(std::process::id().cast_signed()), Some(ours));
    }

    #[test]
    fn process_stat() {
        let stat = "4242 (task man) 7) S 1 4242 4242 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 3 0 \
                    98765 1000 10 18446744073709551615";
        assert_eq!(stat_fields(stat), Some(('S', "98765")));
        assert_eq!(stat_fields("4242 (x) Z"), None);
        assert_eq!(stat_fields("no parenthesis"), None);
    }

    #[test]
    fn age_from_boot() {
        let secs = Duration::from_secs;
        assert_eq!(age_since_boot("12345", 100, secs(200)), Some(Duration::from_millis(76_550)));
        assert_eq!(age_since_boot("250", 1000, Duration::from_millis(250)), Some(Duration::ZERO));
        assert_eq!(age_since_boot("251", 1000, Duration::from_millis(250)), None);
        assert_eq!(age_since_boot("x", 100, secs(1)), None);
        assert_eq!(age_since_boot("1", 0, secs(1)), None);
        assert_eq!(age_since_boot("1", -1, secs(1)), None);
    }

    #[test]
    fn words() {
        assert_eq!(
            nul_words(b"taskman\0--service-pane\0"),
            [b"taskman".to_vec(), b"--service-pane".to_vec()]
        );
        assert_eq!(nul_words(b"a\0b"), [b"a".to_vec(), b"b".to_vec()]);
        assert!(nul_words(b"").is_empty());
        assert_eq!(nul_words(b"\0"), Vec::<Vec<u8>>::new());
    }

    /// `KERN_PROCARGS2`'s layout for `args` and `env`, padded after the path as xnu does.
    fn procargs_buf(args: &[&[u8]], env: &[&[u8]]) -> Vec<u8> {
        let mut buf = libc::c_int::try_from(args.len()).unwrap().to_ne_bytes().to_vec();
        buf.extend_from_slice(b"/usr/local/bin/taskman\0\0\0\0");
        for word in args.iter().chain(env) {
            buf.extend_from_slice(word);
            buf.push(0);
        }
        buf
    }

    #[test]
    fn reads_procargs2() {
        let buf = procargs_buf(&[b"taskman", b"--service-pane"], &[b"TMUX=/tmp/x,1,0", b"A="]);
        let (args, env) = procargs2(&buf).unwrap();
        assert_eq!(args, [b"taskman".to_vec(), b"--service-pane".to_vec()]);
        assert_eq!(env, [b"TMUX=/tmp/x,1,0".to_vec(), b"A=".to_vec()]);
        // The environment ends at an empty entry, what follows it is the kernel's.
        let mut padded = procargs_buf(&[b"taskman"], &[b"A=1"]);
        padded.extend_from_slice(b"\0\0ptr_munge=x\0");
        assert_eq!(procargs2(&padded).unwrap().1, [b"A=1".to_vec()]);
        // Fewer words than it says: cut short.
        let mut short = 3i32.to_ne_bytes().to_vec();
        short.extend_from_slice(b"/bin/x\0a\0b\0");
        assert_eq!(procargs2(&short), None);
        // A last word with no NUL is cut short too.
        let mut cut = procargs_buf(&[b"taskman"], &[]);
        cut.pop();
        assert_eq!(procargs2(&cut), None);
        assert_eq!(procargs2(b"\x01\0"), None);
        assert_eq!(procargs2(&(-1i32).to_ne_bytes()), None);
    }

    #[test]
    fn this_process() {
        let me = i32::try_from(std::process::id()).unwrap();
        assert!(alive(me));
        assert!(matches!(started(me), Read::Got(_)));
        // This test binary has run for under an hour, if for more than nothing.
        let age = own_age().expect("couldn't read this process's start");
        assert!(age < Duration::from_secs(3600), "{age:?}");
        let Read::Got(words) = args(me) else { panic!("couldn't read this process's words") };
        let own: Vec<Vec<u8>> = std::env::args_os().map(|a| a.into_encoded_bytes()).collect();
        assert_eq!(words, own);
        let Read::Got(env) = environment(me) else { panic!("couldn't read its environment") };
        assert!(env.iter().any(|e| e.starts_with(b"PATH=")), "{env:?}");
        assert_eq!(started(0), Read::Gone);
        assert_eq!(args(-1), Read::Gone);
    }

    /// Waits up to 5 seconds for `done`.
    fn wait_for(mut done: impl FnMut() -> bool) -> bool {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < until {
            if done() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    }

    /// What `a_child_as_it_runs` runs: this test binary, which waits.
    #[test]
    #[ignore = "a_child_as_it_runs runs it"]
    fn waits_as_a_child() {
        if std::env::var_os("TASKMAN_PROCESS_TEST").is_some() {
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
    }

    /// A child of this test binary, not a system program such as sleep, whose environment macOS
    /// keeps to itself: taskman reads its own processes'.
    #[test]
    fn a_child_as_it_runs() {
        let exe = std::env::current_exe().unwrap();
        let name = "process::tests::waits_as_a_child";
        let mut child = std::process::Command::new(&exe)
            .args([name, "--exact", "--ignored", "--quiet"])
            .env("TASKMAN_PROCESS_TEST", "a value")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = i32::try_from(child.id()).unwrap();
        let words: Words = [exe.as_os_str().as_encoded_bytes(), name.as_bytes()]
            .into_iter()
            .chain(["--exact", "--ignored", "--quiet"].map(str::as_bytes))
            .map(<[u8]>::to_vec)
            .collect();
        // Until it has run, it's a copy of this process.
        let ran = wait_for(|| args(pid) == Read::Got(words.clone()));
        let env = environment(pid);
        let first = started(pid);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(ran, "never read its words: {:?}", args(pid));
        let Read::Got(env) = env else { panic!("couldn't read its environment: {env:?}") };
        assert!(env.iter().any(|e| e == b"TASKMAN_PROCESS_TEST=a value"), "{env:?}");
        assert!(matches!(first, Read::Got(_)));
        assert_eq!(started(pid), Read::Gone);
    }

    #[test]
    fn a_zombie_is_gone() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = i32::try_from(child.id()).unwrap();
        // Not reaped: it stays a zombie, which `kill` still finds.
        let gone = wait_for(|| started(pid) == Read::Gone);
        let there = alive(pid);
        child.wait().unwrap();
        assert!(gone, "a zombie read as {:?}", started(pid));
        assert!(there);
    }

    #[test]
    fn another_users_process() {
        // init, which is root's where these tests run; not as root, or in a container whose
        // first process is the tester's.
        // SAFETY: getuid reads no memory and can't fail.
        let root = unsafe { libc::getuid() } == 0;
        let own_init = std::fs::metadata("/proc/1")
            .is_ok_and(|m| std::os::unix::fs::MetadataExt::uid(&m) != 0);
        if root || own_init {
            return;
        }
        assert_eq!(started(1), Read::Foreign);
        assert_eq!(args(1), Read::Foreign);
        assert_eq!(environment(1), Read::Foreign);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]

        /// Whatever /proc's field and the ticks a second, reading it never panics.
        #[test]
        fn age_since_boot_takes_anything(
            ticks in "[0-9]{0,22}|\\PC{0,24}",
            hz: libc::c_long,
            now: u64,
        ) {
            let _ = age_since_boot(&ticks, hz, Duration::from_nanos(now));
        }

        /// A start `secs` whole seconds after boot, in ticks of any rate, is `extra` before a
        /// `now` that much later; a tick later than `now` is no age.
        #[test]
        fn age_since_boot_counts_from_the_start(
            secs in 0u64..10_000_000,
            hz in 1u32..100_000,
            extra in 0u64..10_000_000_000,
        ) {
            let ticks = secs * u64::from(hz);
            let now = Duration::from_secs(secs) + Duration::from_nanos(extra);
            let hz = libc::c_long::from(hz);
            let age = age_since_boot(&ticks.to_string(), hz, now);
            prop_assert_eq!(age, Some(Duration::from_nanos(extra)));
            let later = (ticks + 1).to_string();
            prop_assert_eq!(age_since_boot(&later, hz, Duration::from_secs(secs)), None);
        }

        /// Any words and environment read back as they were written. Not an empty first word,
        /// which reads as the padding after the path, as it does for `ps`.
        #[test]
        fn procargs2_round_trips(
            args in proptest::collection::vec("[ -~]{1,12}", 0..6),
            env in proptest::collection::vec("[A-Z]{1,6}=[ -~]{0,10}", 0..6),
        ) {
            let args: Vec<&[u8]> = args.iter().map(|a| a.as_bytes()).collect();
            let env: Vec<&[u8]> = env.iter().map(|e| e.as_bytes()).collect();
            let (got_args, got_env) = procargs2(&procargs_buf(&args, &env)).unwrap();
            prop_assert_eq!(got_args, args.iter().map(|a| a.to_vec()).collect::<Vec<_>>());
            prop_assert_eq!(got_env, env.iter().map(|e| e.to_vec()).collect::<Vec<_>>());
        }

        /// Nothing in the buffer makes it panic.
        #[test]
        fn procargs2_never_panics(buf in proptest::collection::vec(any::<u8>(), 0..64)) {
            let _ = procargs2(&buf);
        }
    }
}
