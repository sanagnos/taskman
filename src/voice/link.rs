//! The connection to the box: one ssh for everything, so there's one login. Its command on the box
//! (`HOLD`) looks around, then waits for the connection to end and deletes the key. Other commands
//! and the socket go through it (ssh's ControlMaster).

use super::Key;
use crate::{proc, untrusted};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

/// Says what's on the box, up to `end`. Then, told to go on, takes the key and keeps it until the
/// connection ends, however it does, unless a newer opening's is there by then. In `sh -c '...'`,
/// so with no single quote.
const HOLD: &str = r#"umask 077
cd "$HOME" || exit 1
state() {
    if cmp -s "$2" ".taskman-voice/$1"; then echo "$1 ours"
    elif [ -e "$2" ] || [ -L "$2" ]; then echo "$1 other"
    else echo "$1 none"; fi
}
echo taskman-voice
echo "home $HOME"
state asoundrc .asoundrc
state client.conf .config/pulse/client.conf
if grep -Eq "^ *[0-9]+ \[" /proc/asound/cards 2> /dev/null; then echo "card yes"; fi
command -v arecord > /dev/null || echo "missing alsa-utils"
plugin=
for f in /usr/lib*/alsa-lib /usr/lib/*/alsa-lib; do
    if [ -e "$f/libasound_module_pcm_pulse.so" ]; then plugin=1; fi
done
[ -n "$plugin" ] || echo "missing libasound2-plugins"
echo end
read -r go || exit 0
cd .taskman-voice || exit 1
rm -f pulse.sock
head -c 256 > cookie
mine=$(cksum < cookie)
echo end
cat > /dev/null
if [ "$(cksum < cookie)" = "$mine" ]; then rm -f cookie pulse.sock; fi"#;

/// How long a command on the box may take.
const PATIENCE: Duration = Duration::from_secs(30);

#[derive(Debug, Default, PartialEq)]
pub enum State {
    #[default]
    None,
    Ours,
    /// There, and not as setup wrote it.
    Other,
}

/// What's on the box.
#[derive(Debug, Default, PartialEq)]
pub struct Look {
    pub home: String,
    pub asoundrc: State,
    pub client: State,
    /// It has a sound card of its own.
    pub card: bool,
    /// The packages it lacks.
    pub missing: Vec<&'static str>,
}

impl Look {
    pub fn read(lines: &[String]) -> Result<Self, String> {
        let mut look = Self::default();
        let state = |word: &str| match word {
            "ours" => State::Ours,
            "none" => State::None,
            _ => State::Other,
        };
        for line in lines {
            match line.split_once(' ').unwrap_or((line, "")) {
                ("home", home) => look.home = home.into(),
                ("asoundrc", word) => look.asoundrc = state(word),
                ("client.conf", word) => look.client = state(word),
                ("card", _) => look.card = true,
                ("missing", "alsa-utils") => look.missing.push("alsa-utils"),
                ("missing", _) => look.missing.push("libasound2-plugins"),
                _ => {}
            }
        }
        // It goes into ssh's -R, where ${NAME} would be a variable of the user's computer.
        if plain(&look.home) {
            Ok(look)
        } else {
            Err("the box's home folder isn't a plain path, so nothing was done".into())
        }
    }

    /// The settings file on the box that isn't taskman's, if there is one, and what to do.
    pub fn others(&self) -> Result<(), String> {
        for (state, file) in [(&self.asoundrc, ASOUNDRC), (&self.client, CLIENT)] {
            if *state == State::Other {
                return Err(format!(
                    "~/{file} on the box isn't as `taskman voice setup` writes it. Move or remove \
                     it, then run setup"
                ));
            }
        }
        Ok(())
    }

    /// The command for the packages the box lacks, if any.
    pub fn packages(&self) -> Option<String> {
        let names = self.missing.join(" ");
        (!names.is_empty()).then(|| {
            format!(
                "The box needs these packages. On Debian or Ubuntu, run there:\n\n  sudo apt \
                 update && sudo apt install --no-install-recommends {names}\n"
            )
        })
    }
}

pub const ASOUNDRC: &str = ".asoundrc";
pub const CLIENT: &str = ".config/pulse/client.conf";

/// Whether a path is absolute and has nothing ssh or a settings file would read as more.
pub fn plain(path: &str) -> bool {
    let fine = |b: u8| b.is_ascii_alphanumeric() || b"/._+@-".contains(&b);
    path.starts_with('/') && path.bytes().all(fine)
}

pub struct Link {
    program: PathBuf,
    control: PathBuf,
    ssh: Child,
    /// Closing it ends the command on the box, and so the connection.
    to: Option<ChildStdin>,
    from: BufReader<std::io::Take<ChildStdout>>,
}

impl Link {
    /// Connects, which may ask for a password or about the box's key on the terminal.
    pub fn open(
        program: impl Into<PathBuf>,
        words: &[String],
        dir: &Path,
    ) -> Result<(Self, Look), String> {
        let (program, control) = (program.into(), dir.join("ssh"));
        // Not in a session of its own, as `proc` would have it: it may need the terminal.
        let mut ssh = Command::new(&program)
            .args(["-T", "-M", "-S"])
            .arg(&control)
            .args(["-o", "ControlPersist=no", "-o", "RemoteCommand=none"])
            .args(["-o", "ClearAllForwardings=yes", "-o", "ForwardAgent=no"])
            .args(["-o", "ForwardX11=no", "-o", "ConnectTimeout=15"])
            .args(["-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=3"])
            .args(words)
            .arg(format!("sh -c '{HOLD}'"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("ssh didn't start: {e}"))?;
        let (Some(to), Some(from), Some(said)) =
            (ssh.stdin.take(), ssh.stdout.take(), ssh.stderr.take())
        else {
            return Err("ssh has no pipes".into());
        };
        // Marked as ssh's, as the box can write here too: it can't pass for taskman's own word.
        std::thread::spawn(move || {
            for line in BufReader::new(said.take(MOST)).lines().map_while(Result::ok) {
                crate::cli::out!("\r\x1b[Kssh: {}", said_there(&line));
            }
        });
        let from = BufReader::new(from.take(MOST));
        let mut link = Self { program, control, ssh, to: Some(to), from };
        let lines = link.answer()?;
        // A login may print before it.
        let start = lines.iter().position(|l| l == "taskman-voice").unwrap_or(lines.len());
        let look = Look::read(&lines[start..])?;
        Ok((link, look))
    }

    /// The box's lines up to `end`. A connection that's cut ends ssh, and so this. A box that's up
    /// and says nothing is waited for: it can't hear anything yet, and ctrl+c works.
    fn answer(&mut self) -> Result<Vec<String>, String> {
        let mut lines = Vec::new();
        for line in self.from.by_ref().lines().map_while(Result::ok) {
            if line == "end" {
                return Ok(lines);
            }
            lines.push(line);
        }
        Err("the connection to the box failed".into())
    }

    /// Gives the box the key, and carries its socket to `socket` here.
    pub fn carry(&mut self, key: &Key, home: &str, socket: &Path) -> Result<(), String> {
        let to = self.to.as_mut().ok_or("the connection has ended")?;
        to.write_all(b"go\n")
            .and_then(|()| to.write_all(key))
            .and_then(|()| to.flush())
            .map_err(|e| format!("couldn't send the box the key: {e}"))?;
        self.answer()?;
        let ends = format!("{home}/.taskman-voice/pulse.sock:{}", socket.display());
        self.through(&["-O", "forward", "-R", &ends], None, Vec::new())
            .map(drop)
            .map_err(|e| format!("the box's ssh server didn't take the socket: {e}"))
    }

    /// Runs a script on the box, with no single quote in it, and gives what it printed.
    pub fn run(&self, script: &str, input: &str) -> Result<String, String> {
        self.through(&[], Some(format!("sh -c '{script}'")), input.into())
    }

    fn through(
        &self,
        options: &[&str],
        command: Option<String>,
        input: Vec<u8>,
    ) -> Result<String, String> {
        let mut ssh = Command::new(&self.program);
        // Without the user's settings for the box, which would be applied a second time, forwards
        // and all. The control socket is enough, so the name means nothing, and the proxy that
        // fails keeps it from connecting anew if that's gone.
        ssh.args(["-F", "none", "-o", "ProxyCommand=false", "-T", "-S"]).arg(&self.control);
        ssh.args(options).arg("box").args(command);
        let most = usize::try_from(MOST).unwrap_or(usize::MAX);
        let out = proc::run_with_input_bounded(&mut ssh, input, PATIENCE, most)
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(said_there(&String::from_utf8_lossy(&out.stderr)))
        }
    }

    pub fn is_up(&mut self) -> bool {
        matches!(self.ssh.try_wait(), Ok(None))
    }
}

/// What the box or ssh said, as one short line: on lines of its own it could pass for taskman's.
pub fn said_there(text: &str) -> String {
    untrusted::line(text.trim()).chars().take(300).collect()
}

/// The most read of what the box prints: on the connection in all, and by one command.
const MOST: u64 = 64 << 10;

/// Ends the connection, by force if the box doesn't answer.
impl Drop for Link {
    fn drop(&mut self) {
        self.to = None;
        for _ in 0..30 {
            if !self.is_up() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.ssh.kill();
        let _ = self.ssh.wait();
    }
}
