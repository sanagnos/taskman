//! `taskman voice`'s setup, open and remove, with made-up devices and a stand-in for ssh that runs
//! the box's side here, in a home folder of its own.

use super::super::command::Place;
use super::super::link::{Link, Look, State, plain};
use super::super::{open, setup};
use super::{Fake, LONG, Short, until};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// The master and the commands through it run what they're given; `-O forward` links the sockets.
/// The plugin is said to be there, as a Mac has none.
const SSH: &str = r#"#!/bin/sh
HOME=ROOT/home PATH=ROOT/bin:$PATH
export HOME PATH
for last; do :; done
case " $* " in *" -M "*) ;; *) echo "$1 $2 $*" | head -1 >> ROOT/through ;; esac
case " $* " in
    *" -M "*) echo $$ > ROOT/pid; echo "Welcome"; sh -c "$last" | sed -l /libasound2/d ;;
    *" forward "*) while [ "$1" != -R ]; do shift; done; ln -s "${2#*:}" "${2%%:*}" ;;
    *) sh -c "$last" ;;
esac
"#;

/// Records if the key it finds is the one the box was given.
const ARECORD: &str = r#"#!/bin/sh
cmp -s "${PULSE_COOKIE:-$HOME/.taskman-voice/cookie}" "$HOME/.taskman-voice/cookie" && exit
echo "arecord: refused"; exit 1
"#;

struct Box {
    root: Short,
    fake: Fake,
}

impl Box {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        // Not in the temporary folder, whose path is too long for a socket.
        let root = PathBuf::from(format!("/tmp/taskman-voice-box-{}-{n}", std::process::id()));
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::create_dir(root.join("bin")).unwrap();
        let it = Self { root: Short(root), fake: Fake::default() };
        it.script("ssh", SSH);
        it.script("bin/arecord", ARECORD);
        it.script("bin/timeout", "#!/bin/sh\nshift; exec \"$@\"\n");
        it
    }

    fn script(&self, name: &str, text: &str) {
        let path = self.root.0.join(name);
        std::fs::write(&path, text.replace("ROOT", &self.root.0.to_string_lossy())).unwrap();
        std::fs::set_permissions(path, PermissionsExt::from_mode(0o700)).unwrap();
    }

    fn home(&self, name: &str) -> PathBuf {
        self.root.0.join("home").join(name)
    }

    /// A process another test starts at this moment has a copy of the last one's lock until it
    /// runs its program, so it may take a few tries.
    fn place(&self) -> Place {
        let mut place = None;
        until("the lock is free", || {
            place = Place::take(self.root.0.join("here")).ok();
            place.is_some()
        });
        place.unwrap()
    }

    fn connect(&self, place: &Place) -> Result<(Link, Look), String> {
        Link::open(self.root.0.join("ssh"), &["-p".into(), "22".into(), "acme".into()], &place.dir)
    }

    fn setup(&self, yes: bool) -> Result<i32, String> {
        self.setup_asking(&mut |_| yes)
    }

    fn setup_asking(&self, agrees: &mut dyn FnMut(&str) -> bool) -> Result<i32, String> {
        let (link, look) = self.connect(&self.place())?;
        setup::setup(&link, &look, agrees)
    }

    fn remove(&self) {
        let (link, look) = self.connect(&self.place()).unwrap();
        assert_eq!(setup::remove(&link, &look), Ok(0));
    }

    fn open(&self, limit: Duration, asked: &AtomicBool) -> Result<i32, String> {
        let place = self.place();
        open::open(self.fake.clone(), || self.connect(&place), &place.dir, limit, asked)
    }

    /// Nothing of an opening is left on either side.
    fn assert_closed(&self) {
        assert_eq!(self.fake.0.mics.load(Ordering::SeqCst), 0);
        assert!(!self.root.0.join("here/sound").exists());
        until("the box deletes the key", || {
            let there = |name| self.home(name).symlink_metadata().is_ok();
            !there(".taskman-voice/cookie") && !there(".taskman-voice/pulse.sock")
        });
    }
}

#[test]
fn setup_asks_then_writes_and_remove_takes_it_all_away() {
    let it = Box::new();
    assert_eq!(it.setup(false), Err("nothing was written".into()));
    assert_eq!(std::fs::read_dir(it.home("")).unwrap().count(), 0);
    assert_eq!(it.setup(true), Ok(0));
    let read = |name| std::fs::read_to_string(it.home(name)).unwrap();
    assert!(read(".asoundrc").contains("pcm.!default { type pulse }"));
    let folder = it.home(".taskman-voice");
    let socket = format!("default-server = unix:{}/pulse.sock\n", folder.display());
    assert!(read(".config/pulse/client.conf").contains(&socket));
    assert_eq!(folder.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(it.setup(false), Ok(0), "set up already: nothing to ask");
    // The user's own ssh settings are for the first connection only.
    let through = std::fs::read_to_string(it.root.0.join("through")).unwrap();
    assert!(through.lines().all(|l| l.starts_with("-F none ") && !l.contains("acme")), "{through}");
    it.remove();
    assert!(!it.home(".asoundrc").exists() && !it.home(".config/pulse").exists());
    assert!(!folder.exists());
}

#[test]
fn a_settings_file_that_isnt_taskmans_stops_it_and_stays() {
    let it = Box::new();
    std::fs::write(it.home(".asoundrc"), "mine").unwrap();
    let why = it.setup(true).unwrap_err();
    assert!(why.starts_with("~/.asoundrc on the box isn't"), "{why}");
    assert_eq!(std::fs::read_dir(it.home("")).unwrap().count(), 1);
    std::fs::remove_file(it.home(".asoundrc")).unwrap();
    // One made while it asks.
    let made = it.setup_asking(&mut |_| std::fs::write(it.home(".asoundrc"), "mine").is_ok());
    assert!(made.unwrap_err().starts_with("couldn't write ~/.asoundrc"));
    assert_eq!(std::fs::read_to_string(it.home(".asoundrc")).unwrap(), "mine");
    std::fs::remove_file(it.home(".asoundrc")).unwrap();
    // One changed since setup is the user's too.
    it.setup(true).unwrap();
    std::fs::write(it.home(".config/pulse/client.conf"), "mine").unwrap();
    let why = it.open(LONG, &AtomicBool::new(false)).unwrap_err();
    assert!(why.starts_with("~/.config/pulse/client.conf on the box isn't"), "{why}");
    it.remove();
    assert_eq!(std::fs::read_to_string(it.home(".config/pulse/client.conf")).unwrap(), "mine");
    assert!(!it.home(".asoundrc").exists());
}

#[test]
fn it_opens_and_closes_when_asked_or_out_of_time_or_cut_off() {
    let it = Box::new();
    it.setup(true).unwrap();
    assert_eq!(it.open(Duration::from_millis(1), &AtomicBool::new(false)), Ok(0));
    it.assert_closed();

    // While it's open: what the box has, and a second opening refused.
    let opened = |then: &dyn Fn(&AtomicBool)| {
        let asked = AtomicBool::new(false);
        std::thread::scope(|s| {
            let open = s.spawn(|| it.open(LONG, &asked));
            until("it's carried to the box", || it.home(".taskman-voice/pulse.sock").exists());
            assert_eq!(it.home(".taskman-voice/cookie").metadata().unwrap().len(), 256);
            let second = Place::take(it.root.0.join("here")).map(drop).unwrap_err();
            assert!(second.contains("already running"), "{second}");
            then(&asked);
            open.join().unwrap()
        })
    };
    assert_eq!(opened(&|asked| asked.store(true, Ordering::SeqCst)), Ok(0));
    it.assert_closed();
    let cut = |_: &AtomicBool| {
        let pid = std::fs::read_to_string(it.root.0.join("pid")).unwrap();
        // SAFETY: kill sends a signal and touches no memory.
        unsafe { libc::kill(pid.trim().parse().unwrap(), libc::SIGKILL) };
    };
    assert_ne!(opened(&cut), Ok(0));
    it.assert_closed();
}

#[test]
fn a_box_that_isnt_ready_or_lets_a_wrong_key_in_isnt_opened() {
    let it = Box::new();
    let why = |part: &str| {
        let why = it.open(LONG, &AtomicBool::new(false)).unwrap_err();
        assert!(why.contains(part), "{why}");
        it.assert_closed();
    };
    why("isn't set up");
    it.setup(true).unwrap();
    it.script("bin/arecord", "#!/bin/sh\n");
    why("got in with a wrong key");
    // On one line, whatever it holds.
    it.script("bin/arecord", "#!/bin/sh\nprintf 'no such device\\nClosed.'; exit 1\n");
    why("can't record: no such device Closed.");
    it.script("bin/arecord", "#!/bin/sh\nyes | head -c 1000000; exit 1\n");
    why("couldn't try it from the box");
}

#[test]
fn a_microphone_that_gives_only_zeros_isnt_heard() {
    let fake = Fake::default();
    let short = Duration::from_millis(200);
    assert_eq!(open::hears(&fake, LONG), Ok(true));
    // The tone's first sample is nothing, and here its only one.
    fake.0.only.store(1, Ordering::SeqCst);
    assert_eq!(open::hears(&fake, short), Ok(false));
    fake.0.refuse.store(true, Ordering::SeqCst);
    assert_eq!(open::hears(&fake, short), Err("the microphone didn't open: made up".into()));
}

#[test]
fn a_log_nobody_takes_never_holds_the_server_up() {
    let folder = Box::new();
    let path = folder.root.0.join("full");
    let name = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    // SAFETY: mkfifo reads the path it's given, which outlives the call.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let unread = std::fs::File::options().read(true).write(true).open(&path).unwrap();
    let log = open::log_to(&path).unwrap();
    let start = Instant::now();
    for _ in 0..100_000 {
        log("a line that fills the pipe");
    }
    assert!(start.elapsed() < LONG);
    drop(unread);
}

#[test]
fn it_closes_at_the_limit_and_once_the_computer_has_slept() {
    let s = Duration::from_secs;
    assert_eq!(open::why_end(s(60), s(60), s(100)), None);
    assert_eq!(open::why_end(s(100), s(100), s(100)), Some(open::End::Time));
    assert_eq!(open::why_end(s(63), s(60), s(100)), Some(open::End::Slept));
    assert!(open::status(s(8 * 3600 - 1)).contains(" 7:59:59 left"));
}

#[test]
fn what_the_box_says_is_read_and_a_home_that_isnt_plain_refused() {
    let read = |lines: &[&str]| Look::read(&lines.iter().map(|l| (*l).into()).collect::<Vec<_>>());
    let look = read(&["taskman-voice", "home /home/dev", "asoundrc ours", "client.conf other"]);
    let look = look.unwrap();
    assert_eq!((&look.asoundrc, &look.client, look.card), (&State::Ours, &State::Other, false));
    assert_eq!(look.packages(), None);
    let look = read(&["home /home/dev", "card yes", "missing alsa-utils"]).unwrap();
    assert!(look.card && look.packages().unwrap().contains("recommends alsa-utils\n"));
    for home in ["/home/${HOME}", "/home/a b", "/home/a:b", "home", ""] {
        assert!(!plain(home) && read(&[&format!("home {home}")]).is_err(), "{home}");
    }
}

/// Opens a real box, or a container, with made-up devices until ctrl+c or two minutes pass:
/// `TASKMAN_VOICE_BOX='-F config acme' cargo test open_by_hand -- --ignored --nocapture`.
#[test]
#[ignore = "a box to try by hand"]
fn open_by_hand() {
    let words = std::env::var("TASKMAN_VOICE_BOX").expect("TASKMAN_VOICE_BOX");
    let words: Vec<String> = words.split(' ').map(String::from).collect();
    let it = Box::new();
    let place = it.place();
    let asked = std::sync::Arc::new(AtomicBool::new(false));
    // As `main` and `command` have it.
    crate::proc::stop_on_signals();
    signal_hook::flag::register(libc::SIGINT, asked.clone()).unwrap();
    let connect = || Link::open("ssh", &words, &place.dir);
    println!("log: {}/log", place.dir.display());
    let ended = open::open(it.fake.clone(), connect, &place.dir, Duration::from_mins(2), &asked);
    assert_eq!(ended, Ok(0));
}
