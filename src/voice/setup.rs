//! What a box needs once: two settings files that send its programs' sound to the socket. Files
//! rather than variables, so that every login and service finds them. A copy of each in
//! `~/.taskman-voice` says which are still as they were written.

use super::link::{ASOUNDRC, CLIENT, Link, Look, State};
use crate::cli::out;

const SOUND: &str = "# Written by `taskman voice setup`; `taskman voice remove` deletes it.
pcm.!default { type pulse }
ctl.!default { type pulse }
";

fn client(home: &str) -> String {
    format!(
        "# Written by `taskman voice setup`; `taskman voice remove` deletes it.
default-server = unix:{home}/.taskman-voice/pulse.sock
cookie-file = {home}/.taskman-voice/cookie
autospawn = no
enable-shm = no
enable-memfd = no
"
    )
}

const REMOVE: &str = r#"cd "$HOME" || exit 1
d=.taskman-voice
if cmp -s .asoundrc $d/asoundrc; then rm -f .asoundrc; fi
if cmp -s .config/pulse/client.conf $d/client.conf; then rm -f .config/pulse/client.conf; fi
rm -f $d/asoundrc $d/client.conf $d/cookie $d/wrong $d/pulse.sock
rmdir $d .config/pulse 2> /dev/null
if [ -e $d ]; then echo "~/.taskman-voice has other files in it" >&2; exit 1; fi"#;

pub fn setup(
    link: &Link,
    look: &Look,
    agrees: &mut dyn FnMut(&str) -> bool,
) -> Result<i32, String> {
    look.others()?;
    if look.card {
        return Err("the box has a sound card of its own, which this would take the place of. \
                    Nothing was written"
            .into());
    }
    if look.asoundrc == State::Ours && look.client == State::Ours {
        out!("The box is set up already.");
    } else {
        let files =
            [("asoundrc", ASOUNDRC, SOUND.to_owned()), ("client.conf", CLIENT, client(&look.home))];
        out!("On the box, this makes the folder ~/.taskman-voice and writes two files:\n");
        for (_, file, text) in &files {
            out!("~/{file}\n{}", text.lines().map(|l| format!("  {l}\n")).collect::<String>());
        }
        out!(
            "Your programs there then send all their sound to your Mac, or nowhere while it's closed."
        );
        if !agrees("Write them? [y/N] ") {
            return Err("nothing was written".into());
        }
        for (name, file, text) in &files {
            // Not over a file made since it asked, and not a text cut off with the connection.
            let script = format!(
                r#"umask 077
cd "$HOME" && mkdir -p .taskman-voice .config/pulse && chmod 700 .taskman-voice &&
{{ cmp -s {file} .taskman-voice/{name} || {{ [ ! -e {file} ] && [ ! -L {file} ]; }}; }} &&
cat > .taskman-voice/{name} && [ "$(wc -c < .taskman-voice/{name})" -eq {} ] &&
cp .taskman-voice/{name} {file}"#,
                text.len()
            );
            link.run(&script, text).map_err(|e| format!("couldn't write ~/{file}: {e}"))?;
        }
        out!("Written.");
    }
    match look.packages() {
        Some(packages) => out!("{packages}\nThen open it: taskman voice open BOX"),
        None => out!("Open it with: taskman voice open BOX"),
    }
    Ok(0)
}

pub fn remove(link: &Link, look: &Look) -> Result<i32, String> {
    link.run(REMOVE, "").map_err(|e| format!("couldn't delete it all: {e}"))?;
    for (state, file) in [(&look.asoundrc, ASOUNDRC), (&look.client, CLIENT)] {
        match state {
            State::Ours => out!("Deleted ~/{file}"),
            State::Other => out!("Left ~/{file}: it isn't as setup wrote it"),
            State::None => {}
        }
    }
    out!("The box has none of taskman's voice settings now. Its packages were left.");
    Ok(0)
}
