//! This PC's ssh side of `taskman remote`: an Ed25519 key of the client's own, made at login and
//! kept in its folder (`auth::dir`), never in ~/.ssh. Its public half is registered with the
//! service at login, which then signs it for the box. To attach, the client writes the
//! certificate, the box's host keys and an ssh config of its own beside the key, and runs plain
//! `ssh -F` with that config: no agent, no forwarding to this PC, ~/.ssh left alone.

use super::Failure;
use super::api::SshCertificate;
use crate::{proc, store, untrusted};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// The key's file in the client's folder; its public half is beside it, with `.pub`.
const KEY: &str = "id_ed25519";

/// The comment the client's key is made with.
const KEY_COMMENT: &str = "taskman-remote";

/// The files a command writes for ssh before it connects.
#[derive(Clone, Copy, Debug)]
pub struct Written {
    /// The certificate for the key.
    certificate: &'static str,
    /// The box's host keys, the only ones ssh takes for it.
    known_hosts: &'static str,
    /// The ssh config `ssh -F` reads.
    config: &'static str,
    /// No terminal, and ssh never asks anything.
    batch: bool,
}

/// `attach`'s, the certificate where ssh looks for one.
pub const ATTACH: Written = Written {
    certificate: "id_ed25519-cert.pub",
    known_hosts: "known_hosts",
    config: "ssh_config",
    batch: false,
};

/// `run`'s, apart from `attach`'s, so neither replaces what the other's ssh is about to read.
pub const RUN: Written = Written {
    certificate: "run_certificate.pub",
    known_hosts: "run_known_hosts",
    config: "run_ssh_config",
    batch: true,
};

/// `ssh-config`'s, for the user's own ssh: one config, which names one of two sets of the rest. A
/// run writes the set the config there doesn't name, then the config over it, so the config names
/// files of its own run at every moment, one stopped part-way included, and an ssh that has just
/// read the config before still finds its files.
const PLAIN: [Written; 2] = [
    Written {
        certificate: "box_certificate_a.pub",
        known_hosts: "box_known_hosts_a",
        config: PLAIN_CONFIG,
        batch: false,
    },
    Written {
        certificate: "box_certificate_b.pub",
        known_hosts: "box_known_hosts_b",
        config: PLAIN_CONFIG,
        batch: false,
    },
];

const PLAIN_CONFIG: &str = "box_ssh_config";

/// What's written for a box, gone with it.
const OF_THE_BOX: [&str; 11] = [
    ATTACH.certificate,
    ATTACH.known_hosts,
    ATTACH.config,
    RUN.certificate,
    RUN.known_hosts,
    RUN.config,
    PLAIN_CONFIG,
    PLAIN[0].certificate,
    PLAIN[0].known_hosts,
    PLAIN[1].certificate,
    PLAIN[1].known_hosts,
];

/// The files the client's ssh keeps in its folder, all removed at logout.
pub const FILES: [&str; 13] = [
    KEY,
    "id_ed25519.pub",
    OF_THE_BOX[0],
    OF_THE_BOX[1],
    OF_THE_BOX[2],
    OF_THE_BOX[3],
    OF_THE_BOX[4],
    OF_THE_BOX[5],
    OF_THE_BOX[6],
    OF_THE_BOX[7],
    OF_THE_BOX[8],
    OF_THE_BOX[9],
    OF_THE_BOX[10],
];

/// The name the config gives the box, and its host keys go by, whatever its address.
pub const HOST: &str = "taskman-box";

/// What runs on the box at attach: taskman's own attach, which joins the tmux of the service that
/// runs taskman there, starting it if needed. Through a login shell, for the user's PATH. Never a
/// tmux started in the ssh login itself, which ends with it.
pub const BOX_COMMAND: &str = "bash -lc 'taskman attach'";

/// The key types the box's host keys may be.
const HOST_KEY_TYPES: [&str; 5] =
    ["ssh-ed25519", "ecdsa-sha2-nistp256", "ecdsa-sha2-nistp384", "ecdsa-sha2-nistp521", "ssh-rsa"];

/// How long making the key may take.
const KEYGEN_LIMIT: Duration = Duration::from_secs(30);

/// `name`, the ssh program to run. Unit tests run a stub in their scratch folder instead
/// (`stub_keygen`), so none depends on the machine's ssh.
fn program(name: &str) -> PathBuf {
    #[cfg(test)]
    return store::scratch::dir().join("bin").join(name);
    #[cfg(not(test))]
    PathBuf::from(name)
}

/// This PC's public key, in OpenSSH's one-line form, made first if there's none in `dir`.
pub fn public_key(dir: &Path) -> Result<String, Failure> {
    crate::token_file::check_dir(dir, super::auth::MOVE_AWAY).map_err(Failure::from)?;
    let key = dir.join(KEY);
    let public = dir.join(format!("{KEY}.pub"));
    if !key.exists() || !public.exists() {
        make_key(dir)?;
    }
    let line = std::fs::read_to_string(&public)
        .map_err(|e| format!("couldn't read {}: {e}", store::tilde(&public)))?;
    let line = line.trim();
    if !is_public_key(line) {
        return Err(format!(
            "{} isn't an Ed25519 public key{}",
            store::tilde(&public),
            super::auth::AGAIN
        )
        .into());
    }
    Ok(line.to_string())
}

fn make_key(dir: &Path) -> Result<(), Failure> {
    crate::token_file::make_dir(dir, super::auth::MOVE_AWAY).map_err(Failure::from)?;
    // A half-made pair from a run that stopped part-way; ssh-keygen would ask before replacing it.
    for f in FILES {
        let _ = std::fs::remove_file(dir.join(f));
    }
    let key = dir.join(KEY);
    let out = proc::run(
        Command::new(program("ssh-keygen"))
            .args(["-q", "-t", "ed25519", "-N", "", "-C", KEY_COMMENT, "-f"])
            .arg(&key),
        KEYGEN_LIMIT,
    )
    .map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => {
            Failure::from("ssh-keygen isn't installed: install OpenSSH's client, then log in again")
        }
        _ => Failure::from(format!("couldn't make this PC's ssh key: {e}")),
    })?;
    if !out.status.success() {
        return Err(format!(
            "couldn't make this PC's ssh key: {}",
            untrusted::line(&String::from_utf8_lossy(&out.stderr))
        )
        .into());
    }
    Ok(())
}

/// Whether `line` is an Ed25519 public key in OpenSSH's one-line form, as the service takes it.
fn is_public_key(line: &str) -> bool {
    let mut words = line.split(' ');
    words.next() == Some("ssh-ed25519")
        && words.next().is_some_and(|b64| {
            // The key's type, then its 32 bytes: 51 bytes, which base64 makes 68 characters
            // with no padding, always starting with the type's.
            b64.len() == 68
                && b64.starts_with(ED25519_START)
                && b64.chars().all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/')
        })
        && !line.chars().any(char::is_control)
}

/// How an Ed25519 key's base64 starts: its type's name and the length of the key that follows.
const ED25519_START: &str = "AAAAC3NzaC1lZDI1NTE5AAAAI";

/// What ssh needs to reach the box, as the service sent it, checked: every field goes into an ssh
/// config or known_hosts line, where a space, a quote or a newline could add an option of the
/// service's choosing.
#[derive(Debug, PartialEq)]
pub struct Target {
    certificate: String,
    address: String,
    port: u16,
    user: String,
    host_keys: Vec<String>,
}

impl Target {
    pub fn read(c: &SshCertificate) -> Result<Self, Failure> {
        let bad = |what: &str| {
            Failure::from(format!(
                "the service sent {what} taskman won't use; try again, and if it says this again, \
                 tell the service"
            ))
        };
        let certificate = key_line(&c.certificate, &["ssh-ed25519-cert-v01@openssh.com"])
            .ok_or_else(|| bad("a certificate"))?;
        if !address(&c.address) {
            return Err(bad("an address for the box"));
        }
        if c.port == 0 {
            return Err(bad("a port for the box"));
        }
        if !user(&c.ssh_user) {
            return Err(bad("a user name for the box"));
        }
        let host_keys: Option<Vec<String>> =
            c.host_keys.iter().map(|k| key_line(k, &HOST_KEY_TYPES)).collect();
        let host_keys = host_keys.filter(|k| !k.is_empty()).ok_or_else(|| bad("host keys"))?;
        Ok(Self {
            certificate,
            address: c.address.clone(),
            port: c.port,
            user: c.ssh_user.clone(),
            host_keys,
        })
    }
}

/// `line`'s type and base64, without its comment, if it's a key or certificate of one of `types`
/// in OpenSSH's one-line form.
fn key_line(line: &str, types: &[&str]) -> Option<String> {
    let mut words = line.trim().split(' ');
    let kind = words.next().filter(|k| types.contains(k))?;
    let b64 = words.next().filter(|b| {
        (16..=16_384).contains(&b.len())
            && b.trim_end_matches('=')
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/')
    })?;
    (!line.chars().any(char::is_control)).then(|| format!("{kind} {b64}"))
}

/// Whether `a` is an IP address, or a host name of letters, digits, dots and dashes.
fn address(a: &str) -> bool {
    a.parse::<std::net::IpAddr>().is_ok()
        || (1..=253).contains(&a.len())
            && a.split('.').all(|label| {
                (1..=63).contains(&label.len())
                    && !label.starts_with('-')
                    && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
}

/// Whether `u` is a user name as Linux takes one.
fn user(u: &str) -> bool {
    (1..=32).contains(&u.len())
        && !u.starts_with('-')
        && u.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Writes the certificate, the box's host keys and the ssh config for `target` in `dir`, the
/// client's own folder, as `files`, replacing those of the time before; the config's path.
pub fn write(dir: &Path, target: &Target, files: Written) -> Result<PathBuf, Failure> {
    crate::token_file::check_dir(dir, super::auth::MOVE_AWAY).map_err(Failure::from)?;
    if !has_key(dir) {
        return Err(key_gone());
    }
    fits_config(dir)?;
    let config = config(dir, target, files);
    let known: String = target.host_keys.iter().map(|k| format!("{HOST} {k}\n")).collect();
    for (name, text) in [
        (files.certificate, format!("{}\n", target.certificate)),
        (files.known_hosts, known),
        (files.config, config),
    ] {
        replace(dir, name, &text)
            .map_err(|e| format!("couldn't write {}: {e}", store::tilde(&dir.join(name))))?;
    }
    Ok(dir.join(files.config))
}

/// This PC's public key as it is now, to tell whether a logout and a login changed it since.
pub fn key_now(dir: &Path) -> Option<String> {
    std::fs::read_to_string(dir.join(format!("{KEY}.pub"))).ok()
}

/// `write` for `ssh-config` (`PLAIN`), one at a time and never beside a logout, which would leave
/// what's written after it: refused when this PC's key is no longer `key`, the one `target`'s
/// certificate was made for. `forget_box` takes no lock, as it would hold a delete up for as long
/// as a logout or a keychain's prompt takes: beside one, files of the box that's gone may be left,
/// which open nothing and go with the next delete or logout.
pub fn write_plain(dir: &Path, target: &Target, key: Option<&str>) -> Result<PathBuf, Failure> {
    let busy = "another taskman is busy with this PC's login: try again in a moment";
    let _held = super::auth::hold_or(dir, busy)?;
    if has_key(dir) && key_now(dir).as_deref() != key {
        return Err("this PC's ssh key changed meanwhile, as a logout and a login do, so nothing \
                    was written: run `taskman remote ssh-config` again"
            .into());
    }
    let there = std::fs::read_to_string(dir.join(PLAIN_CONFIG)).unwrap_or_default();
    let [a, b] = PLAIN;
    let in_use = there.contains(&format!("/{}\"", a.certificate));
    write(dir, target, if in_use { b } else { a })
}

/// Whether this PC's ssh key is in the client's folder `dir`.
pub fn has_key(dir: &Path) -> bool {
    dir.join(KEY).exists()
}

/// Whether the key in `dir` is one the client made, by its public half's comment.
pub fn made_key(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join(format!("{KEY}.pub"))).is_ok_and(|line| {
        let line = line.trim();
        is_public_key(line) && line.split(' ').nth(2) == Some(KEY_COMMENT)
    })
}

pub fn key_gone() -> Failure {
    format!("this PC's ssh key is gone{}", super::auth::AGAIN).into()
}

/// Writes `text` as `name` in `dir`: to a file of its own there, then renamed over the name, which
/// replaces a link by that name rather than write to what it leads to (the user's own
/// known_hosts, say). The temporary file is named as `token_file`'s are, so a logout or a purge
/// finds one an interrupted write left.
fn replace(dir: &Path, name: &str, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.{}-{n}.tmp", std::process::id()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()).and_then(|()| f.sync_all()))
        .and_then(|()| std::fs::rename(&tmp, dir.join(name)));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// The ssh config for `target`, its files in `dir` as `files` names them. `dir` must be one ssh reads
/// as it's written (`path_problem`).
fn config(dir: &Path, target: &Target, files: Written) -> String {
    let dir = dir.to_string_lossy();
    // Quoted for spaces; `%` doubled, as ssh expands `%h` and the like in these paths.
    let path = |name: &str| format!("\"{}/{name}\"", dir.replace('%', "%%"));
    let Target { address, port, user, .. } = target;
    let mut lines = vec![
        "# Written by taskman remote, whole each time; edits are lost.".to_string(),
        format!("Host {HOST}"),
        format!("  HostName {address}"),
        format!("  Port {port}"),
        // A closed port fails in seconds, not at the system's own limit of a minute or two.
        "  ConnectTimeout 15".into(),
        format!("  User {user}"),
        // The host keys go by the box's name, so a new address keeps them.
        format!("  HostKeyAlias {HOST}"),
        format!("  IdentityFile {}", path(KEY)),
        format!("  CertificateFile {}", path(files.certificate)),
        "  IdentitiesOnly yes".into(),
        "  IdentityAgent none".into(),
        // The key and certificate only, never a password prompt; in words older OpenSSH knows.
        "  PreferredAuthentications publickey".into(),
        "  PasswordAuthentication no".into(),
        format!("  UserKnownHostsFile {}", path(files.known_hosts)),
        "  GlobalKnownHostsFile /dev/null".into(),
        // Only the keys the service read from the box: one that doesn't match stops ssh, and
        // none is ever learned from the box itself.
        "  StrictHostKeyChecking yes".into(),
        "  UpdateHostKeys no".into(),
        "  CheckHostIP no".into(),
        "  ForwardAgent no".into(),
        "  ForwardX11 no".into(),
        "  ServerAliveInterval 30".into(),
        "  ServerAliveCountMax 3".into(),
        // The PC's language for taskman there, as the system's own ssh config would send it.
        "  SendEnv LANG LC_*".into(),
    ];
    if files.batch {
        lines.push("  BatchMode yes".into());
        lines.push("  RequestTTY no".into());
    }
    // Port 22 is open to the IPv4 address the service saw: never try IPv6 first and time out.
    if address.parse::<std::net::Ipv6Addr>().is_err() {
        lines.push("  AddressFamily inet".into());
    }
    // No shared connection (ControlMaster): after the PC slept or changed network, the next attach
    // would go over the dead one and sit silent until its keepalives gave up, a minute and a half
    // later.
    lines.join("\n") + "\n"
}

/// Why ssh would read the client's folder `dir` otherwise than it's written in its config, and
/// what to do about it; none when it reads it as written. ssh expands `${VAR}` and a leading `~`
/// in the config's paths, and reads `\` as an escape.
fn path_problem(dir: &Path) -> Option<(&'static str, &'static str)> {
    const NONE_OF: &str =
        "set TASKMAN_CONFIG to a file in a folder whose full path has no $, \\, \" or line break";
    let Some(dir) = dir.to_str() else {
        return Some((
            "its path isn't UTF-8 text",
            "set TASKMAN_CONFIG to a file in a folder whose full path is UTF-8 text",
        ));
    };
    if !dir.starts_with('/') {
        Some(("it isn't a full path", "set TASKMAN_CONFIG to a full path"))
    } else if dir.contains('$') {
        Some(("its path has a $", NONE_OF))
    } else if dir.contains('\\') {
        Some(("its path has a \\", NONE_OF))
    } else if dir.contains('"') {
        Some(("its path has a \"", NONE_OF))
    } else if dir.chars().any(char::is_control) {
        Some(("its path has a line break or another control character", NONE_OF))
    } else {
        None
    }
}

/// Refuses the client's folder `dir` when ssh would read it otherwise than written.
pub fn fits_config(dir: &Path) -> Result<(), Failure> {
    match path_problem(dir) {
        None => Ok(()),
        Some((why, advice)) => Err(Failure::from(format!(
            "{} can't be written in an ssh config, as {why}: {advice}",
            store::tilde(dir)
        ))),
    }
}

/// Whether ssh is installed, where taskman runs it from.
pub fn installed() -> bool {
    on_path(&program("ssh"), std::env::var_os("PATH").as_deref())
}

/// Whether `program` runs: as named, if it's a path, else found in `path`, or where the system
/// looks when PATH isn't set (`/bin:/usr/bin`, as `execvp` does).
fn on_path(program: &Path, path: Option<&std::ffi::OsStr>) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let runnable = |p: &Path| {
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if program.components().count() > 1 {
        return runnable(program);
    }
    let path = path.unwrap_or(std::ffi::OsStr::new("/bin:/usr/bin"));
    std::env::split_paths(path).any(|d| runnable(&d.join(program)))
}

pub const NOT_INSTALLED: &str = "ssh isn't installed: install OpenSSH's client, then try again";

/// Waits until the box `target`'s sshd answers on its port, for a box that has just started,
/// saying so as a step; up to `bound`, trying again each second after a refusal, a connection
/// that didn't come, or one that didn't say it's ssh (a port that a socket unit opens before
/// sshd runs takes connections early).
pub fn wait_for_ssh(target: &Target, bound: Duration) -> Result<(), Failure> {
    use std::net::{IpAddr, SocketAddr};
    eprintln!("  Waiting for ssh…");
    let start = std::time::Instant::now();
    let left = || bound.saturating_sub(start.elapsed());
    // An address needs no lookup. A host name is looked up until it's found, each time within
    // the time left; over IPv4, as the config has ssh connect.
    let mut addrs: Vec<SocketAddr> = match target.address.parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, target.port)],
        Err(_) => Vec::new(),
    };
    loop {
        if addrs.is_empty() && !left().is_zero() {
            addrs = look_up(&target.address, target.port, left().min(SSH_TRY));
        }
        if addrs.iter().any(|a| !left().is_zero() && says_ssh(a, left().min(SSH_TRY))) {
            eprintln!("✔ Waiting for ssh [{} s]", start.elapsed().as_secs());
            return Ok(());
        }
        if left().is_zero() {
            return Err(Failure::from(format!(
                "your box is running, but its ssh didn't answer within {} s: `taskman remote \
                 attach` tries again",
                bound.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_secs(1).min(left()));
    }
}

/// The IPv4 addresses of host `name`, looked up in a thread of its own, as the system's lookup
/// has no time limit: none if it takes longer than `limit`, which leaves the thread to end alone.
fn look_up(name: &str, port: u16, limit: Duration) -> Vec<std::net::SocketAddr> {
    use std::net::ToSocketAddrs;
    let (tx, rx) = std::sync::mpsc::channel();
    let name = name.to_string();
    std::thread::spawn(move || {
        let found: Vec<_> = (name.as_str(), port)
            .to_socket_addrs()
            .map(|a| a.filter(std::net::SocketAddr::is_ipv4).collect())
            .unwrap_or_default();
        let _ = tx.send(found);
    });
    rx.recv_timeout(limit).unwrap_or_default()
}

/// The longest one try at the box's ssh takes, connecting and reading what it says.
const SSH_TRY: Duration = Duration::from_secs(3);

/// Whether `addr` takes a connection and says it's ssh (`SSH-`, first on a line: a server may
/// send other lines before) within `limit`, as a whole.
fn says_ssh(addr: &std::net::SocketAddr, limit: Duration) -> bool {
    use std::io::Read;
    let start = std::time::Instant::now();
    let Ok(mut stream) = std::net::TcpStream::connect_timeout(addr, limit) else { return false };
    let mut said = Vec::new();
    let mut buf = [0u8; 256];
    while said.len() < 4096 {
        let left = limit.saturating_sub(start.elapsed());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            return false;
        }
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => return false,
            Ok(n) => said.extend_from_slice(&buf[..n]),
        }
        if said.starts_with(b"SSH-") || said.windows(5).any(|w| w == b"\nSSH-") {
            return true;
        }
    }
    false
}

/// ssh's own exit code for a failure of its own: it couldn't connect or log in, or the connection
/// was lost.
pub const FAILED: i32 = 255;

/// How ssh ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ended {
    Code(i32),
    Signal(i32),
    /// taskman's terminal closed meanwhile, whatever ssh did then (it exits 255 for a hangup in
    /// a session): there's nobody to tell.
    HungUp,
}

/// Runs ssh into the box with the config at `config`, `BOX_COMMAND` on a terminal there, and
/// waits for it: the terminal is ssh's meanwhile, ctrl+c and the hangup included.
pub fn attach(config: &Path) -> Result<Ended, Failure> {
    let mut cmd = Command::new(program("ssh"));
    cmd.arg("-F").arg(config).args(["-t", "--", HOST, BOX_COMMAND]);
    // Before the terminal is handed off, which leaves a hangup to this flag alone.
    let hung_up = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _ = signal_hook::flag::register(libc::SIGHUP, hung_up.clone());
    // As `taskman resume` hands a CLI the terminal: ignored here, reset by exec there.
    proc::hand_off_terminal();
    for sig in [libc::SIGINT, libc::SIGQUIT] {
        let _ = signal_hook::flag::register(sig, std::sync::Arc::default());
    }
    let line = line_settings();
    let mut child = cmd.spawn().map_err(|e| not_started(&e))?;
    let status = child.wait().map_err(|e| format!("lost ssh: {e}"))?;
    use std::os::unix::process::ExitStatusExt;
    let ended = match (status.code(), status.signal()) {
        // taskman's own hangup only: ssh ended by one alone is said like any signal.
        _ if hung_up.load(std::sync::atomic::Ordering::Relaxed) => Ended::HungUp,
        (Some(code), _) => Ended::Code(code),
        (None, signal) => Ended::Signal(signal.unwrap_or(0)),
    };
    if matches!(ended, Ended::Code(FAILED) | Ended::Signal(_)) {
        put_terminal_back(line.as_ref());
    }
    Ok(ended)
}

/// The settings of the terminal's line (echo, line by line or raw), if stdin is one.
fn line_settings() -> Option<libc::termios> {
    // SAFETY: a termios is plain integers; tcgetattr fills it.
    let mut line: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: tcgetattr writes one termios, into `line`, which outlives the call.
    (unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut line) } == 0).then_some(line)
}

/// Undoes what the box's tmux switched on in the terminal, once ssh ended without tmux doing it: a
/// connection that dropped leaves the alternate screen and the mouse reports on, and ssh puts back
/// only the line's settings (`line`, as they were before it), and not those when it was killed. A
/// terminal tmux never took, as the connection wasn't made, looks as it did.
fn put_terminal_back(line: Option<&libc::termios>) {
    use crossterm::cursor::{RestorePosition, SavePosition, Show};
    use crossterm::style::Print;
    use crossterm::terminal::EnterAlternateScreen;
    use std::io::{IsTerminal, stdout};
    if cfg!(test) {
        return;
    }
    if let Some(line) = line {
        // SAFETY: tcsetattr reads one termios, from `line`, which outlives the call.
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, line) };
    }
    if !stdout().is_terminal() {
        return;
    }
    // The left and right margins, theme reports and the scroll region, whose reset moves the
    // cursor. Then onto the alternate screen, where the terminal isn't on it already: leaving it
    // moves the cursor to where it was on entering, in tmux and xterm even when it isn't on it, and
    // that may be from a program before, above what ssh said.
    let _ = crossterm::execute!(
        stdout(),
        SavePosition,
        Print("\x1b[?69l\x1b[?2031l\x1b[r"),
        RestorePosition,
        EnterAlternateScreen
    );
    crate::release_terminal(false);
    // The arrow keys' and the keypad's usual codes, xterm's modifyOtherKeys off, no colours.
    let _ = crossterm::execute!(stdout(), Print("\x1b[?1l\x1b>\x1b[>4m\x1b[0m"), Show);
}

/// The ssh that runs `command` on the box, with the config at `config` and no terminal there.
pub fn no_terminal(config: &Path, command: &str) -> Command {
    let mut cmd = Command::new(program("ssh"));
    cmd.arg("-F").arg(config).args(["-T", "--", HOST, command]);
    cmd
}

/// Why ssh didn't start.
pub fn not_started(e: &std::io::Error) -> Failure {
    match e.kind() {
        std::io::ErrorKind::NotFound => Failure::from(NOT_INSTALLED),
        _ => Failure::from(format!("couldn't start ssh: {e}")),
    }
}

/// Deletes this PC's key, and whatever else the client's ssh keeps; what's gone already is fine.
/// Only in the client's own folder: never through a link to another, such as ~/.ssh.
pub fn forget(dir: &Path) -> Result<(), Failure> {
    remove(dir, &FILES)
}

/// Deletes what was written for a box, for one that's gone: its certificates, host keys and
/// configs. The key stays, as `forget` deletes it.
pub fn forget_box(dir: &Path) -> Result<(), Failure> {
    remove(dir, &OF_THE_BOX)
}

/// `forget_box` once the box's machine is gone, which it is whatever comes of this: a failure is
/// only said.
pub fn box_gone(dir: &Path) {
    if let Err(f) = forget_box(dir) {
        eprintln!("taskman remote: {}", crate::untrusted::clean(&f.message));
    }
}

fn remove(dir: &Path, files: &[&str]) -> Result<(), Failure> {
    crate::token_file::check_dir(dir, super::auth::MOVE_AWAY).map_err(Failure::from)?;
    for f in files {
        crate::token_file::remove_leftovers(dir, f);
    }
    for f in files {
        let path = dir.join(f);
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("couldn't delete {}: {e}", store::tilde(&path)).into());
            }
            _ => {}
        }
    }
    Ok(())
}

/// A stub `ssh-keygen` (tests/fixtures/ssh-keygen-stub.sh) where `program` looks in unit tests:
/// it writes a made-up key pair where `-f` says, and logs its arguments to `keygen.log` beside it.
#[cfg(test)]
pub fn stub_keygen() {
    stub("ssh-keygen", "ssh-keygen-stub.sh");
}

/// A stub `ssh` (tests/fixtures/ssh-stub.sh) where `program` looks in unit tests: it notes its
/// arguments in `ssh.log` beside it and exits with the code in `ssh.exit` there; its folder.
#[cfg(test)]
pub fn stub_ssh() -> PathBuf {
    stub("ssh", "ssh-stub.sh");
    program("ssh").parent().unwrap().to_path_buf()
}

/// A box's ssh port on this machine: each connection is sent `says`, then closed. Its port.
#[cfg(test)]
pub fn sshd(says: &'static str) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = std::io::Write::write_all(&mut stream, says.as_bytes());
        }
    });
    port
}

/// Puts tests/fixtures/`fixture` where `program` finds `name`. Copied by cp, as the keychain's
/// stub is, never written by this process: a process another test starts meanwhile would inherit
/// the open file, and running the stub would then fail.
#[cfg(test)]
fn stub(name: &str, fixture: &str) {
    let program = program(name);
    std::fs::create_dir_all(program.parent().unwrap()).unwrap();
    let tmp = program.with_extension("tmp");
    let fixture = format!("{}/tests/fixtures/{fixture}", env!("CARGO_MANIFEST_DIR"));
    let copied = Command::new("cp").arg(&fixture).arg(&tmp).status().unwrap();
    assert!(copied.success(), "cp {fixture} {}", tmp.display());
    std::fs::rename(&tmp, &program).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    #[test]
    fn makes_a_key_once_in_its_own_folder() {
        stub_keygen();
        let dir = store::scratch::dir().join("remote-key");
        let key = public_key(&dir).unwrap();
        assert!(key.starts_with("ssh-ed25519 AAAA"), "{key}");
        assert_eq!(std::fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(dir.join(KEY)).unwrap().mode() & 0o777, 0o600);
        assert_eq!(public_key(&dir).unwrap(), key);
        let log = store::scratch::dir().join("bin").join("keygen.log");
        let runs = std::fs::read_to_string(log).unwrap();
        assert_eq!(runs.lines().count(), 1, "{runs}");
        assert!(runs.contains("-t ed25519 -N  -C taskman-remote -f "), "{runs}");
        forget(&dir).unwrap();
        assert!(!dir.join(KEY).exists() && !dir.join("id_ed25519.pub").exists());
        forget(&dir).unwrap();
    }

    #[test]
    fn deletes_nothing_through_a_link() {
        // The client's folder made a link to the user's own ssh folder.
        let ssh = store::scratch::dir().join("dot-ssh");
        std::fs::create_dir_all(&ssh).unwrap();
        std::fs::set_permissions(&ssh, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        for f in FILES {
            std::fs::write(ssh.join(f), "the user's own").unwrap();
        }
        let dir = store::scratch::dir().join("remote-linked");
        std::os::unix::fs::symlink(&ssh, &dir).unwrap();
        let e = forget(&dir).unwrap_err();
        assert!(e.message.contains("is a link, not a folder"), "{}", e.message);
        assert!(FILES.iter().all(|f| ssh.join(f).exists()));
        // Nor makes a key there.
        stub_keygen();
        assert!(public_key(&dir).is_err());
        assert_eq!(std::fs::read_to_string(ssh.join(KEY)).unwrap(), "the user's own");
    }

    #[test]
    fn a_missing_keygen_says_what_to_install() {
        let dir = store::scratch::dir().join("remote-nokeygen");
        let e = public_key(&dir).unwrap_err();
        assert!(e.message.contains("ssh-keygen isn't installed"), "{}", e.message);
    }

    #[test]
    fn knows_an_ed25519_public_key() {
        let key = format!("{ED25519_START}{}", "a+/9".repeat(10) + "abc");
        assert!(is_public_key(&format!("ssh-ed25519 {key} comment here")));
        assert!(is_public_key(&format!("ssh-ed25519 {key}")));
        for bad in [
            "ssh-rsa AAAAB3".to_string(),
            "ssh-ed25519".into(),
            "ssh-ed25519 ".into(),
            "ssh-ed25519 =".into(),
            format!("ssh-ed25519 {}", &key[..67]),
            format!("ssh-ed25519 {key}a"),
            format!("ssh-ed25519 {}$", &key[..67]),
            format!("ssh-ed25519 {}", key.replacen("AAAAC3", "AAAAB3", 1)),
            format!("ssh-ed25519 {key} c\n"),
            String::new(),
        ] {
            assert!(!is_public_key(&bad), "{bad:?}");
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(200))]

        #[test]
        fn a_key_taken_is_one_line_of_the_right_shape(line in "\\PC{0,100}") {
            for line in [line.clone(), format!("ssh-ed25519 {ED25519_START}{line}")] {
                if is_public_key(&line) {
                    let start = format!("ssh-ed25519 {ED25519_START}");
                    proptest::prop_assert!(line.starts_with(&start));
                    proptest::prop_assert!(!line.chars().any(char::is_control));
                    let b64 = line.split(' ').nth(1).unwrap();
                    proptest::prop_assert_eq!(b64.len(), 68);
                }
            }
        }
    }

    fn certificate() -> SshCertificate {
        serde_json::from_value(serde_json::json!({
            "certificate":
                format!("ssh-ed25519-cert-v01@openssh.com {}CertForTestsOnly c", "A".repeat(40)),
            "certificate_expires_at": "2026-12-06T21:40:00Z",
            "address": "192.0.2.44",
            "port": 22,
            "ssh_user": "user_a",
            "host_keys": [format!("ssh-ed25519 {ED25519_START}{} host", "k".repeat(43))],
            "deadline_at": "2026-12-06T21:40:00Z",
            "timer_failed": false
        }))
        .unwrap()
    }

    #[test]
    fn takes_only_fields_that_can_go_in_a_config_as_they_are() {
        let t = Target::read(&certificate()).unwrap();
        assert_eq!(t.address, "192.0.2.44");
        assert!(t.certificate.starts_with("ssh-ed25519-cert-v01@openssh.com AAAA"));
        assert!(!t.certificate.ends_with(" c"), "the comment is dropped");
        assert_eq!(t.host_keys.len(), 1);
        let refused = |change: &dyn Fn(&mut SshCertificate)| {
            let mut c = certificate();
            change(&mut c);
            Target::read(&c).is_err()
        };
        assert!(refused(&|c| c.address = "192.0.2.44\n  ProxyCommand sh".into()));
        assert!(refused(&|c| c.address = "-oProxyCommand=sh".into()));
        assert!(refused(&|c| c.address = "box example".into()));
        assert!(refused(&|c| c.address = String::new()));
        assert!(refused(&|c| c.port = 0));
        assert!(refused(&|c| c.ssh_user = "user_a ProxyCommand".into()));
        assert!(refused(&|c| c.ssh_user = "-l".into()));
        assert!(refused(&|c| c.ssh_user = "user_a\n".into()));
        assert!(refused(
            &|c| c.certificate = c.certificate.replace("ssh-ed25519-cert", "ssh-rsa-cert")
        ));
        assert!(refused(&|c| c.certificate.push('\n')));
        assert!(refused(&|c| c.host_keys.clear()));
        assert!(refused(&|c| c.host_keys.push("ssh-dss AAAAB3NzaC1kc3MAAACBAP".into())));
        assert!(refused(&|c| c.host_keys[0].push_str("\n@cert-authority * ssh-ed25519 AAAA")));
        for ok in ["box-a1.example.com", "2001:db8::1", "10.0.0.1"] {
            assert!(!refused(&|c| c.address = ok.into()), "{ok}");
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(200))]

        #[test]
        fn what_it_takes_holds_nothing_that_ends_a_config_word(
            address in "\\PC{0,30}", user in "\\PC{0,20}", key in "\\PC{0,60}"
        ) {
            let mut c = certificate();
            c.address = address;
            c.ssh_user = user;
            c.host_keys.push(format!("ssh-ed25519 {key}"));
            if let Ok(t) = Target::read(&c) {
                let plain = |s: &str| !s.is_empty()
                    && !s.starts_with('-')
                    && !s.chars().any(|ch| {
                        ch.is_whitespace() || ch.is_control() || "\"'#%".contains(ch)
                    });
                proptest::prop_assert!(plain(&t.address) && plain(&t.user));
                for k in &t.host_keys {
                    proptest::prop_assert_eq!(k.split(' ').count(), 2);
                    proptest::prop_assert!(!k.chars().any(char::is_control));
                }
            }
        }
    }

    #[test]
    fn writes_a_config_of_its_own_for_the_box() {
        stub_keygen();
        let dir = store::scratch::dir().join("remote-attach");
        public_key(&dir).unwrap();
        let config = write(&dir, &Target::read(&certificate()).unwrap(), ATTACH).unwrap();
        assert_eq!(config, dir.join(ATTACH.config));
        let text = std::fs::read_to_string(&config).unwrap();
        for line in [
            "Host taskman-box",
            "  HostName 192.0.2.44",
            "  User user_a",
            "  HostKeyAlias taskman-box",
            "  IdentitiesOnly yes",
            "  IdentityAgent none",
            "  PreferredAuthentications publickey",
            "  StrictHostKeyChecking yes",
            "  GlobalKnownHostsFile /dev/null",
            "  ForwardAgent no",
            "  ServerAliveInterval 30",
        ] {
            assert!(text.lines().any(|l| l == line), "{line}:\n{text}");
        }
        assert!(text.contains(&format!("  IdentityFile \"{}/id_ed25519\"", dir.display())));
        let known = std::fs::read_to_string(dir.join(ATTACH.known_hosts)).unwrap();
        assert!(known.starts_with("taskman-box ssh-ed25519 AAAAC3"), "{known}");
        assert_eq!(known.lines().count(), 1);
        let cert = std::fs::read_to_string(dir.join(ATTACH.certificate)).unwrap();
        assert!(cert.starts_with("ssh-ed25519-cert-v01@openssh.com ") && cert.ends_with("Only\n"));
        // Without the key, nothing to sign in with.
        std::fs::remove_file(dir.join(KEY)).unwrap();
        let e = write(&dir, &Target::read(&certificate()).unwrap(), ATTACH).unwrap_err();
        assert!(e.message.contains("ssh key is gone"), "{}", e.message);
    }

    #[test]
    fn the_installed_ssh_reads_the_config_as_meant() {
        stub_keygen();
        let dir = store::scratch::dir().join("remote ssh -G it's #1 100%");
        public_key(&dir).unwrap();
        let target = Target::read(&certificate()).unwrap();
        let config = write(&dir, &target, ATTACH).unwrap();
        installed_ssh_reads(&dir, &config, ATTACH);
        // For the user's own ssh the same, whichever set it names.
        for files in PLAIN {
            let config = write_plain(&dir, &target, key_now(&dir).as_deref()).unwrap();
            installed_ssh_reads(&dir, &config, files);
        }
    }

    fn installed_ssh_reads(dir: &Path, config: &Path, files: Written) {
        // `-G` prints what ssh would use, and connects to nothing.
        let out = Command::new("ssh").arg("-G").arg("-F").arg(config).args(["--", HOST]).output();
        let Ok(out) = out else { return }; // no ssh here
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(out.status.success(), "{text}{}", String::from_utf8_lossy(&out.stderr));
        // `-G` prints some paths with their `%` tokens expanded, others as written (`%%`).
        let doubled = dir.display().to_string().replace('%', "%%");
        let shown = |l: &str| {
            text.lines().any(|t| t == l || t == l.replace(&*dir.display().to_string(), &doubled))
        };
        let dir = dir.display();
        for line in [
            "hostname 192.0.2.44".to_string(),
            "user user_a".into(),
            "port 22".into(),
            "hostkeyalias taskman-box".into(),
            "stricthostkeychecking true".into(),
            "forwardagent no".into(),
            "identityagent none".into(),
            "identitiesonly yes".into(),
            "requesttty auto".into(),
            "preferredauthentications publickey".into(),
            format!("identityfile {dir}/id_ed25519"),
            format!("certificatefile {dir}/{}", files.certificate),
            format!("userknownhostsfile {dir}/{}", files.known_hosts),
        ] {
            assert!(shown(&line), "{line}:\n{text}");
        }
        // Each attach its own connection: none to share, nor one to join.
        assert!(shown("controlmaster false"), "{text}");
        assert!(!text.lines().any(|l| l.starts_with("controlpath ")), "{text}");
        assert!(!text.lines().any(|l| l.starts_with("remotecommand ")), "{text}");
    }

    /// The certificate and host keys the config for the user's ssh names, as they are now.
    fn plain_files(dir: &Path) -> [String; 2] {
        let text = std::fs::read_to_string(dir.join(PLAIN_CONFIG)).unwrap();
        ["CertificateFile", "UserKnownHostsFile"].map(|option| {
            let line = text.lines().find(|l| l.trim_start().starts_with(option)).unwrap();
            std::fs::read_to_string(line.split('"').nth(1).unwrap()).unwrap()
        })
    }

    /// Run `n`'s: its address, certificate and host key all its own.
    fn of_run(n: usize) -> Target {
        let own = char::from(b'a' + u8::try_from(n).unwrap()).to_string();
        let mut c = certificate();
        c.address = format!("192.0.2.{n}");
        c.certificate = format!("ssh-ed25519-cert-v01@openssh.com AAAA{}", own.repeat(40));
        c.host_keys = vec![format!("ssh-ed25519 {ED25519_START}{}", own.repeat(43))];
        Target::read(&c).unwrap()
    }

    #[test]
    fn a_plain_config_stays_whole_when_a_later_run_fails_part_way() {
        stub_keygen();
        let dir = store::scratch::dir().join("remote-plain-part");
        public_key(&dir).unwrap();
        let key = key_now(&dir);
        let key = key.as_deref();
        write_plain(&dir, &of_run(0), key).unwrap();
        for n in 1..5 {
            let config = std::fs::read_to_string(dir.join(PLAIN_CONFIG)).unwrap();
            let files = plain_files(&dir);
            // A folder in the way of each file the next run writes: it fails there.
            let next = PLAIN[n % 2];
            for name in [next.certificate, next.known_hosts] {
                let _ = std::fs::remove_file(dir.join(name));
                std::fs::create_dir(dir.join(name)).unwrap();
                write_plain(&dir, &of_run(n), key).unwrap_err();
                std::fs::remove_dir(dir.join(name)).unwrap();
                assert_eq!(std::fs::read_to_string(dir.join(PLAIN_CONFIG)).unwrap(), config);
                assert_eq!(plain_files(&dir), files);
            }
            write_plain(&dir, &of_run(n), key).unwrap();
            assert!(plain_files(&dir)[0].contains(&of_run(n).certificate), "{n}");
            // An ssh that read the config before still finds what it names.
            let before = PLAIN[(n + 1) % 2];
            let left = std::fs::read_to_string(dir.join(before.certificate)).unwrap();
            assert!(left.contains(&of_run(n - 1).certificate), "{n}");
        }
        forget_box(&dir).unwrap();
        let names = |w: Written| [w.certificate, w.known_hosts, w.config];
        assert!(PLAIN.iter().flat_map(|w| names(*w)).all(|f| !dir.join(f).exists()));
        assert!(has_key(&dir));
    }

    #[test]
    fn a_plain_config_is_refused_for_a_key_that_changed() {
        stub_keygen();
        let dir = store::scratch::dir().join("remote-plain-key");
        public_key(&dir).unwrap();
        let key = key_now(&dir);
        write_plain(&dir, &of_run(0), key.as_deref()).unwrap();
        // Logged out and in again since the certificate was asked for.
        forget(&dir).unwrap();
        public_key(&dir).unwrap();
        let public = dir.join(format!("{KEY}.pub"));
        std::fs::write(&public, format!("ssh-ed25519 {ED25519_START}{} x\n", "n".repeat(43)))
            .unwrap();
        let e = write_plain(&dir, &of_run(1), key.as_deref()).unwrap_err();
        assert!(e.message.contains("run `taskman remote ssh-config` again"), "{}", e.message);
        assert!(OF_THE_BOX.iter().all(|f| !dir.join(f).exists()));
        // Logged out alone.
        forget(&dir).unwrap();
        let e = write_plain(&dir, &of_run(1), key.as_deref()).unwrap_err();
        assert!(e.message.contains("ssh key is gone"), "{}", e.message);
    }

    #[test]
    fn plain_configs_written_at_once_name_files_of_one_run() {
        stub_keygen();
        let dir = store::scratch::dir().join("remote-plain-at-once");
        public_key(&dir).unwrap();
        let key = key_now(&dir);
        let key = key.as_deref();
        for _ in 0..10 {
            std::thread::scope(|s| {
                for n in 0..4 {
                    let dir = &dir;
                    s.spawn(move || write_plain(dir, &of_run(n), key).unwrap());
                }
            });
            let text = std::fs::read_to_string(dir.join(PLAIN_CONFIG)).unwrap();
            let [certificate, known] = plain_files(&dir);
            let whole = (0..4).map(|n| (n, of_run(n))).any(|(n, t)| {
                text.contains(&format!("  HostName 192.0.2.{n}\n"))
                    && certificate.trim() == t.certificate
                    && known.trim() == format!("{HOST} {}", t.host_keys[0])
            });
            assert!(whole, "{text}{certificate}{known}");
        }
    }

    #[test]
    fn quotes_the_folder() {
        let t = Target::read(&certificate()).unwrap();
        let text = config(Path::new("/home/a b/100%/remote"), &t, ATTACH);
        assert!(text.contains("  IdentityFile \"/home/a b/100%%/remote/id_ed25519\""), "{text}");
        // What ssh would read otherwise than written: never a path it changes.
        for (dir, why) in [
            ("/home/a\"b/remote", "a \""),
            ("/home/a\nb/remote", "line break"),
            ("/home/a${HOME}b/remote", "a $"),
            ("/home/a\\\\b/remote", "a \\"),
            ("~/x/remote", "isn't a full path"),
            ("x/remote", "isn't a full path"),
        ] {
            let e = fits_config(Path::new(dir)).unwrap_err().message;
            assert!(e.contains(why), "{dir}: {e}");
            // The advice fits the reason.
            let full = why == "isn't a full path";
            assert_eq!(e.ends_with("set TASKMAN_CONFIG to a full path"), full, "{e}");
        }
    }

    #[test]
    fn keeps_to_ipv4_unless_the_box_has_only_ipv6_and_gives_up_on_a_closed_port() {
        let t = Target::read(&certificate()).unwrap();
        let text = config(Path::new("/home/a/remote"), &t, ATTACH);
        assert!(text.contains("\n  AddressFamily inet\n"), "{text}");
        assert!(text.contains("\n  ConnectTimeout 15\n"), "{text}");
        assert!(text.contains("\n  SendEnv LANG LC_*\n"), "{text}");
        let six = Target { address: "2001:db8::10".into(), ..t };
        let text = config(Path::new("/home/a/remote"), &six, ATTACH);
        assert!(!text.contains("AddressFamily"), "{text}");
    }

    fn at(port: u16) -> Target {
        let mut c = certificate();
        c.address = "127.0.0.1".into();
        c.port = port;
        Target::read(&c).unwrap()
    }

    #[test]
    fn waits_for_the_boxs_sshd_up_to_a_bound() {
        wait_for_ssh(&at(sshd("SSH-2.0-OpenSSH_9.6\r\n")), Duration::from_secs(5)).unwrap();
        wait_for_ssh(&at(sshd("Welcome.\r\nSSH-2.0-OpenSSH_9.6\r\n")), Duration::from_secs(5))
            .unwrap();
        // Nothing listening (port 1, which no test takes, unlike a port just let go), or a port
        // that takes connections but isn't sshd yet: given up at the bound.
        for port in [1, sshd(""), sshd("HTTP/1.1 400 Bad Request\r\n\r\n")] {
            let started = std::time::Instant::now();
            let e = wait_for_ssh(&at(port), Duration::from_secs(1)).unwrap_err();
            assert!(e.message.contains("didn't answer within 1 s"), "{}", e.message);
            assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        }
        // A port that takes a connection and says nothing: each try ends with the time left.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let started = std::time::Instant::now();
        let port = silent.local_addr().unwrap().port();
        assert!(wait_for_ssh(&at(port), Duration::from_secs(1)).is_err());
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    }

    #[test]
    fn looks_a_host_name_up_within_the_time() {
        let mut c = certificate();
        c.address = "localhost".into();
        c.port = sshd("SSH-2.0-OpenSSH_9.6\r\n");
        wait_for_ssh(&Target::read(&c).unwrap(), Duration::from_secs(5)).unwrap();
        let found = look_up("localhost", 22, Duration::from_secs(5));
        assert!(!found.is_empty() && found.iter().all(std::net::SocketAddr::is_ipv4));
    }

    #[test]
    fn finds_ssh_on_the_path_or_where_the_system_looks_without_one() {
        let dir = store::scratch::dir().join("ssh-on-path");
        std::fs::create_dir_all(&dir).unwrap();
        let ssh = Path::new("ssh");
        assert!(!on_path(ssh, Some(dir.as_os_str())));
        stub("ssh", "ssh-stub.sh");
        let stub_dir = program("ssh").parent().unwrap().to_path_buf();
        assert!(on_path(ssh, Some(stub_dir.as_os_str())));
        assert!(on_path(&program("ssh"), None));
        // No PATH: /bin and /usr/bin, where sh always is.
        assert!(on_path(Path::new("sh"), None));
        assert!(!on_path(Path::new("taskman-no-such-program"), None));
    }

    #[test]
    fn writes_over_a_link_never_through_it() {
        stub_keygen();
        let dir = store::scratch::dir().join("remote-linked");
        public_key(&dir).unwrap();
        let theirs = store::scratch::dir().join("theirs");
        std::fs::create_dir_all(&theirs).unwrap();
        for name in [ATTACH.known_hosts, ATTACH.certificate, ATTACH.config] {
            let own = theirs.join(name);
            std::fs::write(&own, "the user's own\n").unwrap();
            let _ = std::fs::remove_file(dir.join(name));
            std::os::unix::fs::symlink(&own, dir.join(name)).unwrap();
        }
        write(&dir, &Target::read(&certificate()).unwrap(), ATTACH).unwrap();
        for name in [ATTACH.known_hosts, ATTACH.certificate, ATTACH.config] {
            assert_eq!(std::fs::read_to_string(theirs.join(name)).unwrap(), "the user's own\n");
            let meta = std::fs::symlink_metadata(dir.join(name)).unwrap();
            assert!(meta.is_file(), "{name}");
            assert_eq!(meta.permissions().mode() & 0o777, 0o600, "{name}");
        }
        assert!(
            std::fs::read_to_string(dir.join(ATTACH.known_hosts))
                .unwrap()
                .starts_with("taskman-box ")
        );
        // No temporary file left.
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names.iter().all(|n| !n.ends_with(".tmp")), "{names:?}");
    }

    #[test]
    fn runs_ssh_with_its_config_and_taskmans_attach() {
        let bin = stub_ssh();
        let config = store::scratch::dir().join("cfg");
        assert_eq!(attach(&config).unwrap(), Ended::Code(0));
        let log = std::fs::read_to_string(bin.join("ssh.log")).unwrap();
        let args: Vec<&str> = log.lines().collect();
        let config = config.display().to_string();
        assert_eq!(args, ["-F", &config, "-t", "--", "taskman-box", "bash -lc 'taskman attach'"]);
        std::fs::write(bin.join("ssh.exit"), "255").unwrap();
        assert_eq!(attach(Path::new(&config)).unwrap(), Ended::Code(255));
    }

    #[test]
    fn a_logout_deletes_its_own_files_and_leftovers_only() {
        stub_keygen();
        let dir = store::scratch::dir().join("logout-files");
        public_key(&dir).unwrap();
        write(&dir, &Target::read(&certificate()).unwrap(), ATTACH).unwrap();
        let theirs = dir.join("notes");
        std::fs::write(&theirs, "theirs").unwrap();
        // What an interrupted write left.
        let left = dir.join(".known_hosts.123-4.tmp");
        std::fs::write(&left, "").unwrap();
        forget(&dir).unwrap();
        assert!(theirs.exists());
        assert!(!left.exists());
        assert!(FILES.iter().all(|f| !dir.join(f).exists()));
    }
}
