//! Sandboxed sessions: what a sandboxed session needs of the machine it runs on. Its jail is in
//! `jail.rs`.

// The launch through it comes in a later commit; `exec` is `taskman sandbox-exec`'s.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "sandboxed sessions' launch, in a later commit, uses the rest")
)]
pub mod cage;
pub mod env;
pub mod launch;
pub mod preflight;
pub mod readable;
pub mod settings;
pub mod temp;

use std::path::{Path, PathBuf};

/// What a sandboxed session's launch is built from (`preflight::Policy`). Outside Linux, where
/// sandboxed sessions don't start, main.rs's stand-in has one that can't be made.
pub use preflight::Policy;

/// Every folder a sandboxed session can write (the write list), which no program taskman runs for
/// one is found in (`jail::Programs::find_apart`, which resolves each) and no path its environment
/// names leads into (`env`): each clone's folder, its working folder, as written and resolved; and
/// the temporary folders (`temp::Places::folders`): the root that holds each session's own, its
/// `TMPDIR`, and the folders Claude sessions share. Taken on the caller's thread and looked at
/// (`look`) on a worker's, as the root is read from the state folder.
#[derive(Debug, Clone)]
pub struct WriteList {
    clones: Vec<PathBuf>,
    temp: temp::Places,
}

impl WriteList {
    /// The write list with clone records `records`, and this process's temporary folders.
    pub fn new(records: &[crate::clone::Record]) -> WriteList {
        let clones = records.iter().flat_map(|r| [r.path.clone(), r.real.clone()]).collect();
        WriteList { clones, temp: temp::Places::here() }
    }

    /// Where its temporary folders are.
    pub fn places(&self) -> &temp::Places {
        &self.temp
    }

    /// Its folders, each as written and, for the temporary folders, also where it leads, as a
    /// clone's record holds both forms of its own (`env::Writable` compares both).
    pub fn look(&self) -> Vec<PathBuf> {
        let temp = self.temp.folders().into_iter().flat_map(|t| {
            let real = std::fs::canonicalize(&t).ok().filter(|r| *r != t);
            std::iter::once(t).chain(real)
        });
        self.clones.iter().cloned().chain(temp).collect()
    }
}

/// The entries of a project's list setting ("Also readable", "Also reachable"), as typed:
/// separated by commas, spaces around each dropped, empty ones left out.
pub fn entries(text: &str) -> Vec<String> {
    text.split(',').map(str::trim).filter(|e| !e.is_empty()).map(String::from).collect()
}

/// A host a sandboxed session may reach ("Also reachable"), as Claude Code's sandbox takes one in
/// `sandbox.network.allowedDomains`: an exact name or address, lowercased, with a port if one is
/// given (which keeps it to that port; with none, every port), an IPv6 address in brackets. Claude
/// Code's settings reference says so of `allowedDomains`
/// (code.claude.com/docs/en/settings-reference, read 2026-12-14), as do
/// anthropic-experimental/sandbox-runtime's domain-pattern.ts and resolved-address-guard.ts (commit
/// 0bbebed, 2026-11-12). No wildcard: `*.example.com` would let a session reach any host of the
/// domain's, one its owner never meant (which the public suffix list would be needed to bound).
/// Never this machine's names (any with a label `localhost`, `localhost` and digits,
/// `ip6-localhost` or `ip6-loopback`) or addresses (loopback, unspecified, which reaches it too),
/// nor a cloud's metadata service's (link-local addresses, `169.254.169.254`, and the others
/// `refused` lists), which answers with the machine's credentials; nor those carried in an IPv6
/// address (mapped, IPv4-compatible, IPv4-translated, NAT64's well-known prefix, 6to4). A private
/// network's are taken, for a git server of its own. Best effort, and closed: what a name resolves
/// to is the resolver's, which taskman doesn't judge (Claude Code's proxy refuses a listed name
/// that resolves to this machine or a metadata service), and an address carried another way
/// (Teredo, a network's own NAT64 prefix) is taken.
pub fn host(text: &str) -> Result<String, String> {
    use std::net::IpAddr;
    let text = text.trim().to_ascii_lowercase();
    let shown = crate::untrusted::line(&text);
    if text.contains('*') {
        return Err(format!("{shown}: give each host by its full name; wildcards aren't taken"));
    }
    // An IPv6 address goes in brackets with a port, as in a URL.
    let (name, port) = match text.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((addr, "")) => (addr, None),
            Some((addr, port)) => match port.strip_prefix(':') {
                Some(port) => (addr, Some(port)),
                None => return Err(format!("{shown}: put a port after ], as [::2]:22")),
            },
            None => return Err(format!("{shown}: close the address with ]")),
        },
        None if text.matches(':').count() > 1 => (text.as_str(), None),
        None => match text.rsplit_once(':') {
            Some((name, port)) => (name, Some(port)),
            None => (text.as_str(), None),
        },
    };
    if let Some(port) = port
        && !(port.bytes().all(|b| b.is_ascii_digit())
            && port.parse::<u16>().is_ok_and(|p| p > 0)
            && !port.starts_with('0'))
    {
        return Err(format!("{shown}: the port after : is a number from 1 to 65535"));
    }
    let address = match name.parse::<IpAddr>() {
        Ok(IpAddr::V6(v6)) => Some(v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4)),
        Ok(v4) if !text.starts_with('[') => Some(v4),
        _ => None,
    };
    let Some(address) = address else {
        if text.starts_with('[') {
            return Err(format!("{shown}: brackets go around an IPv6 address only"));
        }
        return named(&text, name, &shown);
    };
    if refused(address) {
        return Err(format!(
            "{shown}: taskman doesn't allow this machine's or the cloud's metadata addresses"
        ));
    }
    // Claude Code's sandbox takes an IPv6 address in brackets only.
    let address = match address {
        IpAddr::V6(v6) => format!("[{v6}]"),
        v4 @ IpAddr::V4(_) => v4.to_string(),
    };
    Ok(port.map_or(address.clone(), |port| format!("{address}:{port}")))
}

/// `host` for a name, `text` as typed (lowercased, with its port) and `name` without its port.
fn named(text: &str, name: &str, shown: &str) -> Result<String, String> {
    let label = |l: &str| {
        (1..=63).contains(&l.len())
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    // A name ends in a word: what ends in a number is an address in a form a resolver may still
    // read (`127.1`, `0x7f.0.0.1`, `2130706433`). A trailing dot is said once the rest is a name.
    let (name, dotted) = name.strip_suffix('.').map_or((name, false), |bare| (bare, true));
    let last = name.rsplit('.').next().unwrap_or_default();
    if name.is_empty()
        || name.len() > 253
        || !name.split('.').all(label)
        || !last.starts_with(|c: char| c.is_ascii_alphabetic())
    {
        return Err(format!("{shown} isn't a host name, like example.com or example.com:8080"));
    }
    if dotted {
        return Err(format!("{shown}: leave out the trailing dot"));
    }
    // `localhost4.localdomain4` and `localhost6.localdomain6` too, as some systems name it.
    let local = |l: &str| {
        l.strip_prefix("localhost").is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
            // Debian's names for IPv6's loopback, in its default /etc/hosts.
            || l == "ip6-localhost"
            || l == "ip6-loopback"
    };
    if name.split('.').any(local) || METADATA.contains(&name) {
        return Err(format!(
            "{shown}: taskman doesn't allow this machine's names or the cloud's metadata service \
             names"
        ));
    }
    if !name.contains('.') {
        return Err(format!("{shown}: give a host by its full name, like git.example.com"));
    }
    Ok(text.to_string())
}

/// Clouds' names for their metadata services: Google Cloud's and AWS's.
const METADATA: [&str; 2] = ["metadata.google.internal", "instance-data.ec2.internal"];

/// Whether `host` refuses an address: this machine's, or a metadata service's. An IPv4-mapped
/// address comes as its IPv4 one.
fn refused(address: std::net::IpAddr) -> bool {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    match address {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.octets()[0] == 0
                || v4.is_broadcast()
                // Link-local, where most clouds' metadata service answers.
                || v4.is_link_local()
                // Alibaba Cloud's metadata service, and Azure's WireServer.
                || v4 == Ipv4Addr::new(100, 100, 100, 200)
                || v4 == Ipv4Addr::new(168, 63, 129, 16)
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            let carried = |hi: u16, lo: u16| {
                refused(IpAddr::V4(Ipv4Addr::from((u32::from(hi) << 16) | u32::from(lo))))
            };
            // AWS's metadata service and EKS's Pod Identity Agent, over IPv6, and Google Cloud's
            // metadata service on an IPv6-only machine.
            let services = [
                Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254),
                Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x23),
                Ipv6Addr::new(0xfd20, 0xce, 0, 0, 0, 0, 0, 0x254),
            ];
            v6.is_loopback()
                || v6.is_unspecified()
                || (s[0] & 0xffc0) == 0xfe80
                || services.contains(&v6)
                // IPv4-compatible (deprecated; `::` and `::1` among them).
                || s[..6] == [0; 6]
                // Carrying an IPv4 address that's refused: IPv4-translated, NAT64's well-known
                // prefix, and 6to4.
                || (s[..6] == [0, 0, 0, 0, 0xffff, 0] && carried(s[6], s[7]))
                || (s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] && carried(s[6], s[7]))
                || (s[0] == 0x2002 && carried(s[1], s[2]))
        }
    }
}

/// A folder a sandboxed session may also read ("Also readable"), as typed: `~/path` or `/path`,
/// with no `..`, and not in the project's checkout at `repo`, which a sandboxed session is kept
/// from (its clone is its copy). Only what the text says: what it leads to is judged as each
/// session starts, off the UI thread.
pub fn readable(text: &str, home: &Path, repo: &Path) -> Result<PathBuf, String> {
    use std::path::Component;
    let shown = crate::untrusted::line(text);
    let path = match text.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if text == "~" => home.to_path_buf(),
        None if text.starts_with('/') => PathBuf::from(text),
        None => return Err(format!("{shown}: give a folder as ~/path or /path")),
    };
    if path.components().any(|c| c == Component::ParentDir) {
        return Err(format!("{shown}: give the folder without .."));
    }
    if path.starts_with(repo) || repo.starts_with(&path) {
        return Err(format!(
            "{shown} is the project's checkout, or holds it: a sandboxed session works in a clone \
             of its own and doesn't read the checkout"
        ));
    }
    Ok(path)
}

/// The folders Windows drives are mounted on, under WSL: the folder they go under (`[automount]
/// root` in `/etc/wsl.conf`, `/mnt` by default), and each drive mounted anywhere else, as with
/// `root = /` (`/c`, `/d`) or a drive in `/etc/fstab`, as `/proc/self/mountinfo` lists them
/// (`drive_mounts`). Read on every Linux, whether or not the kernel says it's WSL's, as drvfs
/// mounts exist only under WSL anyway; read whether or not Windows programs can be started
/// (interop), as the drives are mounted either way. None on other systems. Err when the mounts
/// can't be read or aren't in mountinfo's format: a drive taskman doesn't know of would be left
/// reachable.
pub fn drives() -> Result<Vec<PathBuf>, String> {
    #[cfg(test)]
    if let Some(drives) = tests::DRIVES.with_borrow(Clone::clone) {
        return Ok(drives);
    }
    if !cfg!(target_os = "linux") {
        return Ok(Vec::new());
    }
    let info = std::fs::read_to_string("/proc/self/mountinfo")
        .map_err(|e| format!("couldn't read the mounts, to find any Windows drives: {e}"))?;
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    let wsl = release.to_ascii_lowercase().contains("microsoft");
    let conf = std::fs::read_to_string("/etc/wsl.conf").unwrap_or_default();
    drives_in(&info, wsl, &conf)
}

/// `drives` from the text of mountinfo and `wsl.conf`, `wsl` when the kernel says it's WSL's: the
/// drives' folder counts when it's WSL or any drive is mounted.
fn drives_in(mountinfo: &str, wsl: bool, wsl_conf: &str) -> Result<Vec<PathBuf>, String> {
    if !recognised(mountinfo) {
        return Err("the mounts aren't in the format taskman knows, to find any Windows drives \
                    (/proc/self/mountinfo)"
            .into());
    }
    let mounts = drive_mounts(mountinfo);
    let mut out = Vec::new();
    if wsl || !mounts.is_empty() {
        out.push(automount_root(wsl_conf));
    }
    for m in mounts {
        if !out.iter().any(|o| m.starts_with(o)) {
            out.push(m);
        }
    }
    Ok(out)
}

/// Whether a mountinfo's text is in the format `drive_mounts` reads: some lines, each with its
/// mount point fifth and the ` - ` before the file system's kind.
fn recognised(mountinfo: &str) -> bool {
    let mut lines = mountinfo.lines().filter(|l| !l.trim().is_empty()).peekable();
    lines.peek().is_some()
        && lines.all(|l| {
            l.split_once(" - ").is_some_and(|(head, tail)| {
                head.split(' ').nth(4).is_some_and(|p| p.starts_with('/'))
                    && tail.split(' ').count() >= 3
            })
        })
}

/// The mount points of Windows drives in a `/proc/self/mountinfo`'s text: `drvfs` mounts, which
/// WSL 2 lists as `9p` with `aname=drvfs` (or as `virtiofs` from a `drvfs…` source), each with
/// the octal escapes of its path undone. Never `/`, nor a path that isn't absolute.
fn drive_mounts(mountinfo: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for line in mountinfo.lines() {
        let Some((head, tail)) = line.split_once(" - ") else { continue };
        let Some(point) = head.split(' ').nth(4) else { continue };
        let mut tail = tail.split(' ');
        let (kind, source, options) =
            (tail.next().unwrap_or(""), tail.next().unwrap_or(""), tail.next().unwrap_or(""));
        let drive = kind == "drvfs"
            || (kind == "9p" && options.split([',', ';']).any(|o| o == "aname=drvfs"))
            || (kind == "virtiofs" && source.starts_with("drvfs"));
        let point = unescape_mount(point);
        if drive && point.is_absolute() && point != Path::new("/") && !out.contains(&point) {
            out.push(point);
        }
    }
    out
}

/// A mountinfo path with its `\NNN` octal escapes (a space is `\040`) undone, byte for byte, so
/// a name that isn't UTF-8 stays the folder it names.
fn unescape_mount(text: &str) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let octal = bytes.get(i + 1..i + 4).filter(|d| d.iter().all(|b| (b'0'..=b'7').contains(b)));
        match (bytes[i], octal) {
            (b'\\', Some(d)) => {
                out.push(d.iter().fold(0u8, |n, b| n.wrapping_mul(8).wrapping_add(b - b'0')));
                i += 4;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    PathBuf::from(std::ffi::OsString::from_vec(out))
}

/// The drives folder a `wsl.conf`'s text names (`[automount]`'s `root`), `/mnt` when it names
/// none, or none that's an absolute path.
fn automount_root(conf: &str) -> PathBuf {
    let mut section = String::new();
    let mut root = None;
    for line in conf.lines().map(str::trim) {
        if let Some(head) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = head.trim().to_ascii_lowercase();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        if section == "automount" && key.trim().eq_ignore_ascii_case("root") {
            let value = value.split('#').next().unwrap_or("").trim().trim_matches('"').trim();
            root = Some(value.to_string());
        }
    }
    let root =
        root.filter(|r| r.starts_with('/') && !r.contains(['\0', '\n'])).unwrap_or("/mnt".into());
    let trimmed = root.trim_end_matches('/');
    PathBuf::from(if trimmed.is_empty() { "/mnt" } else { trimmed })
}

/// The first runnable file named `program` in `path`'s folders, resolved. Only absolute folders
/// count: a relative one names a different folder in each folder a command runs in, the session's
/// own included.
pub fn resolve(program: &str, path: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(program))
        .find(|p| runnable(p))
        .and_then(|p| std::fs::canonicalize(p).ok())
}

/// `resolve`, from no folder a sandboxed session can write (`writable`, each as given and
/// resolved): a folder of `path`'s in or under one, as written or resolved, isn't looked in, and
/// a program found that resolves into one is refused. Else a session could put its own program
/// where taskman, or the CLI, finds it. Ok(None) when there's none.
pub fn resolve_apart(
    program: &str,
    path: &std::ffi::OsStr,
    writable: &[PathBuf],
) -> Result<Option<PathBuf>, String> {
    let mut forms = writable.to_vec();
    forms.extend(writable.iter().filter_map(|w| std::fs::canonicalize(w).ok()));
    let inside = |p: &Path| forms.iter().any(|w| p.starts_with(w));
    let kept = path_apart(path, writable)?;
    match resolve(program, &kept) {
        Some(p) if inside(&p) => Err(format!(
            "{} is in a folder a sandboxed session can write, so taskman won't run it",
            crate::untrusted::path(&p)
        )),
        found => Ok(found),
    }
}

/// `path` without its folders in or under one a sandboxed session can write (`writable`, each as
/// given and resolved), as written or resolved: what `resolve_apart` looks in, and the `PATH` a
/// program taskman runs before the session's judged is given, as one it runs could look there.
pub fn path_apart(
    path: &std::ffi::OsStr,
    writable: &[PathBuf],
) -> Result<std::ffi::OsString, String> {
    let mut forms = writable.to_vec();
    forms.extend(writable.iter().filter_map(|w| std::fs::canonicalize(w).ok()));
    let inside = |p: &Path| forms.iter().any(|w| p.starts_with(w));
    let kept: Vec<PathBuf> = std::env::split_paths(path)
        .filter(|d| !inside(d) && !std::fs::canonicalize(d).is_ok_and(|r| inside(&r)))
        .collect();
    std::env::join_paths(kept).map_err(|e| format!("couldn't read PATH: {e}"))
}

/// `p` as the sandbox's settings take a path, None when they can't: not absolute, not text, or
/// with a character they'd read as a pattern or a second line (`PATTERN`).
pub fn plain(p: &Path) -> Option<&str> {
    p.to_str().filter(|s| s.starts_with('/') && !s.contains(PATTERN))
}

/// Characters a path the sandbox's settings are given can't hold: its rules read them as patterns.
pub(crate) const PATTERN: [char; 9] = ['*', '?', '[', ']', '{', '}', '\\', '\n', '\r'];

/// Whether `p` is a file with an execute bit set, for its owner, its group or others.
fn runnable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use proptest::prelude::*;

    thread_local! {
        /// The drives `drives` gives on this thread, in place of the machine's.
        pub static DRIVES: std::cell::RefCell<Option<Vec<PathBuf>>> =
            const { std::cell::RefCell::new(None) };
    }

    #[test]
    fn takes_exact_hosts_only() {
        for (typed, host) in [
            ("example.com", "example.com"),
            (" API.Example.com ", "api.example.com"),
            ("example.com:8080", "example.com:8080"),
            ("10.0.0.2:443", "10.0.0.2:443"),
            ("192.168.1.4", "192.168.1.4"),
            ("fd00::2", "[fd00::2]"),
            ("[FD00::2]:22", "[fd00::2]:22"),
            ("[fd00::2]", "[fd00::2]"),
            ("git.internal", "git.internal"),
            // Tailscale's addresses, and a NAT64 one of a private network's.
            ("100.64.0.1", "100.64.0.1"),
            // A name that only starts like this machine's.
            ("localhostname.example.com", "localhostname.example.com"),
            ("64:ff9b::a00:2", "[64:ff9b::a00:2]"),
        ] {
            assert_eq!(super::host(typed).as_deref(), Ok(host), "{typed}");
        }
        for typed in [
            "*.example.com",
            "example.*",
            "",
            "exa mple.com",
            "-example.com",
            "example.com:",
            "example.com:0",
            "example.com:65536",
            "example.com:080",
            "https://example.com",
            "example.com/path",
            "a..b",
            // This machine.
            "localhost",
            "localhost:22",
            "a.localhost",
            "127.0.0.1",
            "127.8.9.1:2375",
            "::1",
            "[::1]:22",
            "::ffff:127.0.0.1",
            "0.0.0.0",
            "0.1.2.3",
            "::",
            "255.255.255.255",
            // Link-local, and the metadata service.
            "169.254.169.254",
            "169.254.169.254:80",
            "fe80::1",
            "[fe80::1]:80",
            "::ffff:169.254.169.254",
            "metadata.google.internal",
            "instance-data.ec2.internal",
            "fd00:ec2::254",
            "[fd00:ec2::254]:80",
            "100.100.100.200",
            "::7f00:1",
            "64:ff9b::a9fe:a9fe",
            "localhost.localdomain",
            "localhost.example.com",
            "localhost4.localdomain4",
            "localhost6.localdomain6",
            "ip6-localhost",
            "ip6-loopback",
            "ip6-localhost.example.com",
            "fd00:ec2::23",
            "[fd20:ce::254]:80",
            "168.63.129.16",
            "::ffff:0:127.0.0.1",
            "2002:a9fe:a9fe::",
            "[example.com]",
            "[example.com]:443",
            "example.com.",
            // Addresses in other forms, and one-word names.
            "127.1",
            "2130706433",
            "0x7f.0.0.1",
            "1.2.3.4.5",
            "intranet",
            "[127.0.0.1]",
            "[fd00::2]x",
            "[fd00::2",
        ] {
            assert!(super::host(typed).is_err(), "{typed}");
        }
        let dot = super::host("git.example.com.").unwrap_err();
        assert!(dot.ends_with("leave out the trailing dot"), "{dot}");
        // Said once: a bad name with a dot is said to be no host name, not to drop the dot first.
        let bad = super::host("exa_mple.com.").unwrap_err();
        assert!(bad.contains("isn't a host name"), "{bad}");
        assert_eq!(entries(" a.com, ,b.com,"), ["a.com", "b.com"]);
    }

    #[test]
    fn takes_readable_folders_outside_the_checkout() {
        let (home, repo) = (Path::new("/home/tester"), Path::new("/home/tester/src/acme"));
        let read = |t: &str| readable(t, home, repo);
        assert_eq!(read("~/notes"), Ok(PathBuf::from("/home/tester/notes")));
        assert_eq!(read("/opt/docs"), Ok(PathBuf::from("/opt/docs")));
        assert_eq!(
            read("/home/tester/src/acme-docs"),
            Ok(PathBuf::from("/home/tester/src/acme-docs"))
        );
        for refused in [
            "notes",
            "./notes",
            "~user/x",
            "/opt/../home",
            "~/src/acme",
            "~/src/acme/docs",
            "~/src",
            "~",
            "/",
        ] {
            assert!(read(refused).is_err(), "{refused}");
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// Whatever is typed, a host that's taken is lowercase, has no wildcard, and is taken
        /// again as it is.
        #[test]
        fn a_host_taken_is_taken_again(
            text in prop_oneof![
                "[a-zA-Z0-9.:*/ \\[\\]-]{0,24}",
                "(127|169|0|10|255)\\.[0-9]{1,3}\\.[0-9]{1,3}\\.[0-9]{1,3}(:[0-9]{1,5})?",
                "\\[?(::|fe80|fd00|::ffff)(:[0-9a-f]{0,4}){0,3}(\\]:[0-9]{1,3})?",
                "(localhost|[a-z]{1,5})(\\.(localhost[0-9]?|[a-z]{1,5})){1,3}(:[0-9]{1,4})?",
            ]
        ) {
            if let Ok(h) = super::host(&text) {
                prop_assert!(!h.contains('*') && !h.contains('/') && !h.contains(' '));
                prop_assert_eq!(&h, &h.to_ascii_lowercase());
                prop_assert_eq!(super::host(&h), Ok(h.clone()));
                // Never this machine nor link-local, written any way.
                let bare = h.strip_prefix('[').map_or_else(
                    || h.rsplit_once(':').map_or(h.as_str(), |(a, _)| a),
                    |rest| rest.split_once(']').map_or(rest, |(a, _)| a),
                );
                if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
                    let ip = match ip {
                        std::net::IpAddr::V6(v6) => {
                            v6.to_ipv4_mapped().map_or(ip, std::net::IpAddr::V4)
                        }
                        v4 @ std::net::IpAddr::V4(_) => v4,
                    };
                    prop_assert!(!ip.is_loopback() && !ip.is_unspecified(), "{h}");
                    match ip {
                        std::net::IpAddr::V4(v4) => {
                            prop_assert!(!v4.is_link_local() && v4.octets()[0] != 0, "{h}");
                        }
                        std::net::IpAddr::V6(v6) => {
                            prop_assert!(v6.segments()[0] & 0xffc0 != 0xfe80, "{h}");
                        }
                    }
                }
                let labels = h.split(['.', ':']);
                let local = |l: &str| {
                    l.strip_prefix("localhost").is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
                        || l == "ip6-localhost"
                        || l == "ip6-loopback"
                };
                prop_assert!(!labels.into_iter().any(local), "{h}");
            }
        }

        /// This machine's and the metadata services' addresses are refused however they're
        /// written: as an address, carried in IPv6 (mapped, IPv4-compatible, IPv4-translated,
        /// NAT64, 6to4), in brackets, with a port, in capitals, padded with spaces, and in the
        /// forms `inet_aton` reads (one number, hex, octal, fewer parts), with a trailing dot. The
        /// list is written out here, apart from `host`'s.
        #[test]
        fn this_machines_and_metadata_addresses_are_refused_however_written(
            v4 in prop_oneof![
                (any::<u8>(), any::<u8>(), any::<u8>()).prop_map(|(b, c, d)| [127, b, c, d]),
                (any::<u8>(), any::<u8>(), any::<u8>()).prop_map(|(b, c, d)| [0, b, c, d]),
                (any::<u8>(), any::<u8>()).prop_map(|(c, d)| [169, 254, c, d]),
                Just([169, 254, 169, 254]),
                Just([255, 255, 255, 255]),
                Just([100, 100, 100, 200]),
                Just([168, 63, 129, 16]),
            ],
            v6 in prop_oneof![
                Just("::1".to_string()),
                Just("::".to_string()),
                Just("0:0:0:0:0:0:0:1".to_string()),
                Just("fd00:ec2::254".to_string()),
                Just("fd00:0ec2:0000:0000:0000:0000:0000:0254".to_string()),
                Just("fd00:ec2::23".to_string()),
                Just("fd20:ce::254".to_string()),
                (0xfe80u16..=0xfebf, any::<u16>()).prop_map(|(a, b)| format!("{a:x}::{b:x}")),
            ],
            port in 1u16..,
            spelling in 0usize..24,
        ) {
            let [a, b, c, d] = v4;
            let n = u32::from_be_bytes(v4);
            let (hi, lo) = (u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d]));
            let written = match spelling {
                0 => format!("{a}.{b}.{c}.{d}"),
                1 => format!("{a}.{b}.{c}.{d}:{port}"),
                2 => format!("::ffff:{a}.{b}.{c}.{d}"),
                3 => format!("[::FFFF:{a}.{b}.{c}.{d}]:{port}"),
                4 => format!("::ffff:{hi:X}:{lo:x}"),
                5 => format!("::{a}.{b}.{c}.{d}"),
                6 => format!("[64:ff9b::{hi:x}:{lo:x}]"),
                7 => format!("{n}"),
                8 => format!("0x{n:X}"),
                9 => format!("0{a:o}.0{b:o}.0{c:o}.0{d:o}"),
                10 => format!("0x{a:x}.0x{b:x}.0x{c:x}.0x{d:x}"),
                11 => format!("{a}.{}", u32::from_be_bytes([0, b, c, d])),
                12 => format!("{a}.{b}.{lo}"),
                13 => format!("{a}.{b}.{c}.{d}."),
                14 => v6.clone(),
                15 => format!("[{}]", v6.to_uppercase()),
                16 => format!("[{v6}]:{port}"),
                17 => format!("::ffff:0:{a}.{b}.{c}.{d}"),
                18 => format!("[2002:{hi:x}:{lo:x}::1]:{port}"),
                19 => format!("64:ff9b::{a}.{b}.{c}.{d}"),
                20 => format!(" \t{a}.{b}.{c}.{d} "),
                21 => format!("0X{n:X}"),
                22 => format!("\t[{v6}] "),
                _ => format!("::ffff:{a}.{b}.{c}.{d}").to_uppercase(),
            };
            prop_assert!(super::host(&written).is_err(), "{written} was taken");
        }

        /// Whatever is typed, a folder that's taken is absolute, has no .., and neither holds
        /// nor is inside the checkout.
        #[test]
        fn a_readable_folder_is_outside_the_checkout(text in "[~/a-z. ]{0,20}") {
            let (home, repo) = (Path::new("/home/tester"), Path::new("/home/tester/src/acme"));
            let text = format!("{text}{}", if text.len() % 3 == 0 { "/src/acme" } else { "" });
            if let Ok(p) = readable(&text, home, repo) {
                prop_assert!(p.is_absolute(), "{p:?}");
                let up = std::path::Component::ParentDir;
                prop_assert!(!p.components().any(|c| c == up), "{p:?}");
                prop_assert!(!p.starts_with(repo) && !repo.starts_with(&p), "{p:?}");
            }
        }
    }

    #[test]
    fn the_write_list_holds_every_clone_and_the_temporary_folders() {
        use crate::clone::{Stage, tests::record};
        let mut r = record(Stage::Ready);
        r.real = "/real/clones/ENG-52".into();
        let list = WriteList::new(&[r]);
        // SAFETY: getuid reads no memory and can't fail.
        let uid = unsafe { libc::getuid() };
        let parent = temp::parent();
        let shared = parent.join(format!("claude-{uid}"));
        let folders = list.look();
        assert_eq!(
            folders,
            [PathBuf::from("/work/clones/ENG-52"), "/real/clones/ENG-52".into(), shared.clone()]
        );
        // Once made, the root is on it too, whatever the list was taken before.
        let root = temp::ready_root(&crate::store::state_dir(), &parent).unwrap();
        assert!(list.look().contains(&root), "{:?}", list.look());
    }

    #[test]
    fn the_write_list_holds_a_temporary_folder_where_it_leads_too() {
        let dir = crate::store::scratch::dir().join("write-list-linked");
        let _ = std::fs::remove_dir_all(&dir);
        // SAFETY: getuid reads no memory and can't fail.
        let uid = unsafe { libc::getuid() };
        let (data, linked) = (dir.join("data/tmp"), dir.join("home-tmp"));
        std::fs::create_dir_all(data.join(format!("claude-{uid}"))).unwrap();
        std::os::unix::fs::symlink(&data, &linked).unwrap();
        let temp = temp::Places {
            state: dir.join("state"),
            parent: dir.join("parent"),
            env: vec![("TMPDIR".into(), linked.clone().into())],
        };
        let list = WriteList { clones: Vec::new(), temp };
        let folders = list.look();
        let shared = format!("claude-{uid}");
        assert!(folders.contains(&linked.join(&shared)), "{folders:?}");
        let real = std::fs::canonicalize(data.join(&shared)).unwrap();
        assert!(folders.contains(&real), "{folders:?}");
    }

    #[test]
    fn finds_programs_on_path_by_absolute_folders_only() {
        let dir = crate::store::scratch::dir().join("sandbox-on-path");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = std::fs::canonicalize(dir).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(dir.join("bwrap"), "").unwrap();
        std::fs::set_permissions(dir.join("bwrap"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        std::fs::write(dir.join("socat"), "").unwrap();
        let path = std::env::join_paths(["/nonexistent".into(), dir.clone()]).unwrap();
        assert_eq!(resolve("bwrap", &path), Some(dir.join("bwrap")));
        // Not runnable, or not there.
        assert_eq!((resolve("socat", &path), resolve("nope", &path)), (None, None));
        // A relative folder would mean the session's own folder, which it can write: one that
        // leads to the same folder from here is still passed over.
        let up = std::env::current_dir().unwrap().components().count() - 1;
        let relative = PathBuf::from("../".repeat(up)).join(dir.strip_prefix("/").unwrap());
        assert!(relative.join("bwrap").is_file(), "the relative folder doesn't lead there");
        let relative = std::env::join_paths([relative]).unwrap();
        assert_eq!(resolve("bwrap", &relative), None);
    }

    #[test]
    fn reads_the_drives_from_mountinfo() {
        let info = "\
82 85 0:36 / /usr/lib/wsl/drivers ro,nosuid - 9p drivers ro,aname=drivers;fmask=222
135 85 0:70 / /mnt/c rw,noatime - 9p C:\\134 rw,aname=drvfs;path=C:\\;uid=1000
136 85 0:71 / /d rw,noatime - 9p D:\\134 rw,aname=drvfs;path=D:\\;uid=1000
137 85 0:72 / /media/my\\040drive rw - drvfs E: rw
138 85 0:73 / /f rw - virtiofs drvfsaF rw
139 85 0:74 / / rw - ext4 /dev/sdc rw
140 85 0:75 / /home rw - 9p home rw,aname=home";
        assert!(recognised(info));
        assert_eq!(
            drive_mounts(info),
            ["/mnt/c", "/d", "/media/my drive", "/f"].map(PathBuf::from).to_vec()
        );
        assert!(drive_mounts("").is_empty());
        assert!(drive_mounts("garbage\n1 2 3 - 9p x aname=drvfs").is_empty());
        // Nothing, or a line out of format, isn't recognised: the drives can't be told.
        assert!(!recognised(""));
        assert!(!recognised("garbage\n1 2 3 - 9p x aname=drvfs"));
        assert!(!recognised(&format!("{info}\nno separator here")));
        // Any Linux: the drives found count, and their folder, whatever the kernel says.
        let found = drives_in(info, false, "").unwrap();
        assert_eq!(found, ["/mnt", "/d", "/media/my drive", "/f"].map(PathBuf::from).to_vec());
        // No drives on a kernel that isn't WSL's: none.
        let plain = "139 85 0:74 / / rw - ext4 /dev/sdc rw";
        assert_eq!(drives_in(plain, false, "").unwrap(), Vec::<PathBuf>::new());
        assert_eq!(drives_in(plain, true, "").unwrap(), [PathBuf::from("/mnt")]);
        // Mounts that can't be told refuse, on any kernel.
        assert!(drives_in("", false, "").is_err());
        assert!(drives_in("garbage", true, "").is_err());
        // A mount point that isn't UTF-8 is kept byte for byte.
        use std::os::unix::ffi::OsStrExt;
        let odd = "141 85 0:76 / /x\\377y rw - drvfs G: rw";
        let got = drive_mounts(odd);
        assert_eq!(got[0].as_os_str().as_bytes(), b"/x\xffy");
    }

    /// This machine's mounts can be read and told, and on WSL its drives' folder is among them.
    #[cfg(target_os = "linux")]
    #[test]
    fn reads_this_machines_drives() {
        let found = drives().unwrap();
        let release = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
        if release.to_ascii_lowercase().contains("microsoft") {
            assert!(!found.is_empty());
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(200))]
        /// Any text gives absolute mount points, never `/`, and never panics.
        #[test]
        fn any_mountinfo_gives_absolute_drives(info in "(.{0,40}( - )?.{0,40}\n){0,4}") {
            let _ = recognised(&info);
            for m in drive_mounts(&info) {
                prop_assert!(m.is_absolute() && m != Path::new("/"));
            }
        }
    }

    /// The drives folder WSL mounts under: `[automount] root`, quoted or not, with a comment
    /// after it, and `/mnt` for anything else.
    #[test]
    fn reads_the_drives_folder_from_wsl_conf() {
        assert_eq!(automount_root(""), PathBuf::from("/mnt"));
        assert_eq!(automount_root("[automount]\nroot = /win/\n"), PathBuf::from("/win"));
        assert_eq!(
            automount_root("[Automount]\nRoot=\"/drives/\" # here\n"),
            PathBuf::from("/drives")
        );
        assert_eq!(automount_root("[network]\nroot = /x\n"), PathBuf::from("/mnt"));
        assert_eq!(automount_root("[automount]\nroot = relative\n"), PathBuf::from("/mnt"));
        assert_eq!(automount_root("[automount]\nroot = /\n"), PathBuf::from("/mnt"));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]
        /// Whatever the file holds, the folder is absolute, never the root, and ends in no slash.
        #[test]
        fn any_wsl_conf_gives_an_absolute_drives_folder(conf in ".{0,200}") {
            let root = automount_root(&conf);
            prop_assert!(root.is_absolute() && root != Path::new("/"));
            prop_assert!(!root.to_string_lossy().ends_with('/'));
        }
    }
}
