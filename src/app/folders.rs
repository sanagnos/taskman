//! The new project form's Path field: the folders listed under it as it's typed, to pick one with
//! ↑/↓ and fill it in. What's typed is a folder and the start of a name in it (`typed`); the
//! folder is read on a thread (`read`, `Msg::Folders`), once however much of the name is typed,
//! and the names that start so are listed, repositories first.
//!
//! Any folder can be typed: one on a network drive that hangs, one with 100,000 entries, one that
//! can't be read. So a read stops at `MOST` entries or after `LIMIT`, says what it has before it
//! looks into any folder, and only `READS` run at once: one stuck in the system can't be stopped,
//! and mustn't be joined by another with each key. Typing the path in full needs none of it.
//!
//! No git runs here: git of taskman's runs only in a resolved folder that's apart from sandboxed
//! sessions' clones (`clone::allowed`), which is looked at as the project is added.

use super::forms::List;
use super::projects::expand_tilde;
use super::sync::Msg;
use super::{App, Field, Form, FormKind, Mode};
use crate::{store, untrusted};
use crossterm::event::KeyCode;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

const PATH: &str = "Path";
const HINT: &str = "the folder you work in: a repository, or any folder";

/// Folders listed under Path at once.
const SHOWN: usize = 5;

/// The most entries of a folder looked at, and the longest it's read for, checked between entries.
const MOST: usize = 10_000;
const LIMIT: Duration = Duration::from_secs(2);

/// The most folders read at once. More than one, so a folder that hangs doesn't stop the next one
/// typed from being listed.
const READS: usize = 3;

/// The folders listed under a form's Path.
pub(super) struct Folders {
    /// The folder they're in, as typed.
    dir: PathBuf,
    /// None while it's being read.
    got: Option<Result<Listing, String>>,
    /// The names the field's list shows, in its order: what ↑/↓ highlights.
    shown: Vec<String>,
}

/// The folders in a folder, as far as it was read.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Listing {
    /// Repositories first, then by name.
    folders: Vec<Folder>,
    /// Links are among them, once looked at: until then a name typed in full may be one's.
    links: bool,
    /// The read stopped before the end, so there may be more.
    cut: bool,
    /// Folders left out because the field couldn't hold their names, or show them as they are: not
    /// UTF-8, or with characters that act on a terminal or draw as nothing.
    unnamed: usize,
}

#[derive(Clone, Debug, PartialEq)]
struct Folder {
    name: String,
    repo: bool,
}

/// What's typed in Path, taken apart.
#[derive(Debug, PartialEq)]
struct Typed<'a> {
    /// What comes before the name, as typed: up to its last `/`, or `~/`.
    base: &'a str,
    /// The folder `base` names.
    dir: PathBuf,
    /// The start of a name in it, or nothing.
    start: &'a str,
    /// A name on its own, which is looked for in the home folder. Saved as it is, it would name one
    /// in the folder taskman was started in.
    bare: bool,
}

fn typed(value: &str) -> Typed<'_> {
    let value = value.trim();
    let (base, start, bare) = match value.rfind('/') {
        Some(i) => (&value[..=i], &value[i + 1..], false),
        None => match value.strip_prefix('~') {
            Some(start) => ("~/", start, false),
            None => ("~/", value, true),
        },
    };
    // Without the `/` at its end, so it's the same folder however it's typed.
    Typed { base, dir: expand_tilde(base).components().collect(), start, bare }
}

impl Listing {
    /// The folders whose names start with `start`, in any case. Hidden ones only once a dot is
    /// typed.
    fn starting(&self, start: &str) -> Vec<&Folder> {
        let lower = start.to_lowercase();
        self.folders
            .iter()
            .filter(|f| start.starts_with('.') || !f.name.starts_with('.'))
            .filter(|f| f.name.to_lowercase().starts_with(&lower))
            .collect()
    }

    fn sort(&mut self) {
        self.folders.sort_by_cached_key(|f| (!f.repo, f.name.to_lowercase(), f.name.clone()));
    }
}

/// The Path field of a new project's form.
pub(super) fn field(value: String) -> Field {
    let mut field = Field::text(PATH, value, HINT);
    field.list.focused_lines = SHOWN + 1;
    field
}

/// The Path `key` (Enter or Tab) fills in from the folders listed under it, None when the key does
/// what it does in any field. Nothing is added or left that the field doesn't show, so both only
/// fill in:
/// - the folder highlighted;
/// - a name on its own that's a folder in the list: the list shows it in the home folder, while
///   saved as typed it would be one in the folder taskman was started in;
/// - Tab, the only folder that starts with what's typed, once they're all listed. Not when that's
///   its whole name (in any case, as macOS takes it): a path typed in full tabs on.
pub(super) fn fills(form: &Form, key: KeyCode) -> Option<String> {
    let field = form.fields.get(form.focus).filter(|f| f.label == PATH)?;
    let tab = key == KeyCode::Tab;
    if !tab && key != KeyCode::Enter {
        return None;
    }
    let folders = form.folders.as_ref()?;
    let typed = typed(&field.value);
    let fill = |name: &str| Some(format!("{}{name}/", typed.base));
    if let Some(at) = field.list.at {
        return fill(folders.shown.get(at)?);
    }
    let listing = folders.got.as_ref()?.as_ref().ok().filter(|_| folders.dir == typed.dir)?;
    let found = listing.starting(typed.start);
    if typed.start.is_empty() {
        return None;
    }
    if typed.bare && found.iter().any(|f| f.name == typed.start) {
        return fill(typed.start);
    }
    match found[..] {
        [only] if tab && listing.links && !listing.cut => {
            let whole = only.name.to_lowercase() == typed.start.to_lowercase();
            if whole && !typed.bare { None } else { fill(&only.name) }
        }
        _ => None,
    }
}

/// Path's hint, and its list of folders while it's focused.
fn folder_rows(form: &mut Form) {
    let Some(i) = form.fields.iter().position(|f| f.label == PATH) else { return };
    // Room for the longest list, whatever it lists and wherever the focus is, so the form doesn't
    // grow and shrink with each folder typed.
    let mut list = List { focused_lines: SHOWN + 1, ..List::default() };
    let mut hint = HINT.to_string();
    let mut shown = Vec::new();
    if let Some(folders) = form.folders.as_ref().filter(|_| form.focus == i) {
        let field = &form.fields[i];
        let typed = typed(&field.value);
        match &folders.got {
            None => list.lines = vec![format!("Reading {}…", written(&folders.dir))],
            Some(Err(e)) => hint = e.clone(),
            Some(Ok(listing)) => {
                let found = listing.starting(typed.start);
                // The highlight stays on its folder when marks and links come in and move it.
                let at = field.list.at.and_then(|a| folders.shown.get(a));
                list.at = at.and_then(|name| found.iter().position(|f| f.name == *name));
                list.top = field.list.top;
                list.window(found.len(), SHOWN, |n| {
                    let f = found[n];
                    // The mark goes first, so a long name cut to fit never takes it along.
                    format!("{}  {}", if f.repo { "repo" } else { "    " }, f.name)
                });
                shown = found.iter().map(|f| f.name.clone()).collect();
                hint = said(&typed, field.value.trim().is_empty(), &found, listing);
            }
        }
    }
    if let Some(folders) = form.folders.as_mut() {
        folders.shown = shown;
    }
    form.fields[i].list = list;
    form.fields[i].hint = hint;
    let (tab, enter) = (fills(form, KeyCode::Tab), fills(form, KeyCode::Enter));
    let list = &mut form.fields[i].list;
    (list.tab_fills, list.enter_fills) = (tab.is_some(), enter.is_some());
}

/// Keys no longer go to `form`: Path lists nothing, and its folder is read again once they do.
pub(super) fn left(form: &mut Form) {
    form.folders = None;
    folder_rows(form);
}

/// What the hint says of the folders `found` for what's `typed` (nothing at all, when `empty`).
fn said(typed: &Typed, empty: bool, found: &[&Folder], listing: &Listing) -> String {
    let dir = written(&typed.dir);
    let exact = found.iter().any(|f| f.name == typed.start);
    let mut said = if empty {
        match found {
            [] => "a repository or any folder: type its path".into(),
            _ => {
                format!("a repository or any folder: type its path, or ↑/↓ to choose one in {dir}")
            }
        }
    } else if typed.start.is_empty() {
        match found {
            [] => "Enter adds this folder; it has none in it to choose".to_string(),
            _ => "Enter adds this folder, or ↑/↓ to choose one in it".into(),
        }
    } else if found.is_empty() {
        format!("no folder in {dir} starts with {}", untrusted::line(typed.start))
    } else if exact && typed.bare {
        format!("Enter or Tab fills in ~/{}", typed.start)
    } else if exact {
        "Enter adds this folder, or ↑/↓ to choose".into()
    } else if typed.bare {
        format!("↑/↓ to choose one in {dir}, or keep typing")
    } else {
        "↑/↓ to choose, or keep typing".into()
    };
    if listing.cut {
        // Typing more doesn't find those: only the ones read are matched.
        said.push_str(". There may be more than these: type the name in full if it isn't listed");
    }
    match listing.unnamed {
        0 => {}
        1 => said.push_str(". One more isn't listed: its name has characters that can't be shown"),
        n => said.push_str(&format!(
            ". {n} more aren't listed: their names have characters that can't be shown"
        )),
    }
    said
}

/// Folder `dir` for a hint: `~` for the home folder itself.
fn written(dir: &Path) -> String {
    if dir == store::home() { "~".into() } else { untrusted::path(dir) }
}

impl App {
    /// Lists the folders under a new project's Path while it's focused: those in the folder typed
    /// so far, which is read in the background when it's another than before.
    pub(super) fn list_folders(&mut self, form: &mut Form) {
        if !matches!(form.kind, FormKind::Project) {
            return;
        }
        match form.fields.get(form.focus).filter(|f| f.label == PATH) {
            Some(field) => {
                let dir = typed(&field.value).dir;
                if form.folders.as_ref().is_none_or(|f| f.dir != dir) {
                    form.folders = Some(Box::new(Folders { dir, got: None, shown: Vec::new() }));
                }
                self.read_folders(form);
            }
            // Read again when focus comes back: a folder may have been made meanwhile.
            None => form.folders = None,
        }
        folder_rows(form);
    }

    /// Starts reading the folder `form` waits for, unless it's being read already or `READS`
    /// others are: then the end of one of those starts it (`folders_read`), if it's still the one
    /// typed.
    fn read_folders(&mut self, form: &Form) {
        let Some(f) = form.folders.as_ref().filter(|f| f.got.is_none()) else { return };
        if self.folder_reads.len() >= READS || self.folder_reads.contains(&f.dir) {
            return;
        }
        let dir = f.dir.clone();
        self.folder_reads.push(dir.clone());
        // Unit tests answer with `Msg::Folders` themselves: what they type names folders of the
        // machine they run on.
        if cfg!(test) {
            return;
        }
        let what = format!("listing the folders in {}", written(&dir));
        let (reporter, failed) = (self.reporter(), dir.clone());
        let work = move || {
            let so_far = |l: &Listing| {
                reporter.send(Msg::Folders(dir.clone(), Ok(l.clone()), false));
            };
            let got = read(&dir, &store::home(), cfg!(target_os = "macos"), LIMIT, so_far);
            Msg::Folders(dir, got, true)
        };
        self.reporter().spawn(what, work, move |e| Msg::Folders(failed, Err(e), true));
    }

    /// What's in the folder `dir` came in, all of it when the read is `over`: the form lists it if
    /// it's still the folder typed, whichever form asked.
    pub(super) fn folders_read(&mut self, dir: &Path, got: Result<Listing, String>, over: bool) {
        if over {
            self.folder_reads.retain(|d| d != dir);
        }
        let form = match &mut self.mode {
            Mode::Settings(s) => &mut s.form,
            Mode::Form(f) => f,
            _ => return,
        };
        if let Some(f) = form.folders.as_mut().filter(|f| f.dir == dir) {
            f.got = Some(got);
            folder_rows(form);
        } else if over && form.folders.is_some() {
            let blank = Box::new(Form::new(FormKind::Ticket, "", vec![]));
            let form = std::mem::replace(form, blank);
            self.read_folders(&form);
            match &mut self.mode {
                Mode::Settings(s) => s.form = form,
                Mode::Form(f) => *f = form,
                _ => {}
            }
        }
    }
}

/// The folders in `dir`, looked at for `limit` at most. `so_far` gets the names as soon as they're
/// read, and again with the repositories marked, before a next step that could hang: looking into
/// a folder can wait on a mount whose server is gone, and following a link can lead to one. Only
/// this one folder is read, so links that loop only fail to resolve. `mac` leaves alone the folders
/// macOS asks about first (`asks`).
fn read(
    dir: &Path,
    home: &Path,
    mac: bool,
    limit: Duration,
    so_far: impl Fn(&Listing),
) -> Result<Listing, String> {
    let until = Instant::now() + limit;
    let late = || Instant::now() >= until;
    let entries = std::fs::read_dir(dir).map_err(|e| {
        let dir = written(dir);
        match e.kind() {
            ErrorKind::NotFound => format!("{dir} isn't there"),
            ErrorKind::NotADirectory => format!("{dir} isn't a folder"),
            ErrorKind::PermissionDenied => {
                format!("{dir} can't be read (no permission): type the path in full")
            }
            _ => format!("couldn't read {dir}: {e}. Type the path in full"),
        }
    })?;
    let mut listing = Listing::default();
    let mut links = Vec::new();
    for (n, entry) in entries.enumerate() {
        let Some(entry) = entry.ok().filter(|_| n < MOST && !late()) else {
            listing.cut = true;
            break;
        };
        // What the folder itself says of each entry, on most file systems, so nothing is asked of
        // the entries.
        let Ok(kind) = entry.file_type() else { continue };
        if !kind.is_dir() && !kind.is_symlink() {
            continue;
        }
        match entry.file_name().into_string().ok().filter(|name| untrusted::shows(name)) {
            Some(name) if kind.is_symlink() => links.push(name),
            Some(name) => listing.folders.push(Folder { name, repo: false }),
            None if kind.is_dir() => listing.unnamed += 1,
            None => {}
        }
    }
    listing.sort();
    so_far(&listing);
    let marked = |folder: &Path| !(mac && asks(folder, dir, home)) && repository(folder);
    for f in &mut listing.folders {
        if late() {
            break;
        }
        f.repo = marked(&dir.join(&f.name));
    }
    listing.sort();
    if !links.is_empty() {
        so_far(&listing);
    }
    for name in links {
        if late() {
            listing.cut = true;
            break;
        }
        let Ok(folder) = std::fs::canonicalize(dir.join(&name)) else { continue };
        if folder.is_dir() {
            listing.folders.push(Folder { name, repo: marked(&folder) });
        }
    }
    listing.links = true;
    listing.sort();
    Ok(listing)
}

/// Whether `folder` is a repository's main checkout, by its `.git` alone: a folder, or a link to
/// one. A `.git` file isn't marked: it's a linked worktree's or a submodule's, and with a worktree
/// a ticket beside the repository they would crowd the repositories out of the list. They're
/// listed with the other folders.
fn repository(folder: &Path) -> bool {
    std::fs::symlink_metadata(folder.join(".git")).is_ok_and(|m| m.is_dir() || m.is_symlink())
}

/// Whether looking into `folder`, listed from `dir`, could have macOS ask the user whether the
/// terminal may see the user's files there: Desktop, Documents and Downloads, the Library and media
/// folders, and drives. Only once the path typed goes into one is it read, as the user asked.
fn asks(folder: &Path, dir: &Path, home: &Path) -> bool {
    const HOME: [&str; 7] =
        ["Desktop", "Documents", "Downloads", "Library", "Movies", "Music", "Pictures"];
    let place = |p: &Path| -> Option<PathBuf> {
        let (root, drive) = match p.strip_prefix(home) {
            Ok(_) => (home, false),
            Err(_) => (Path::new("/Volumes"), true),
        };
        let Component::Normal(name) = p.strip_prefix(root).ok()?.components().next()? else {
            return None;
        };
        (drive || HOME.iter().any(|h| name.eq_ignore_ascii_case(h))).then(|| root.join(name))
    };
    place(folder).is_some_and(|p| place(dir) != Some(p))
}

/// A listing of folders `names`, a `*` before a repository's, as the read gives it at its end.
#[cfg(test)]
pub(crate) fn listing(names: &[&str]) -> Listing {
    let folder = |name: &&str| match name.strip_prefix('*') {
        Some(name) => Folder { name: name.into(), repo: true },
        None => Folder { name: name.to_string(), repo: false },
    };
    let mut listing =
        Listing { folders: names.iter().map(folder).collect(), links: true, ..Listing::default() };
    listing.sort();
    listing
}

#[cfg(test)]
impl Listing {
    /// As it is before the links are looked at.
    pub(crate) fn before_links(self) -> Self {
        Listing { links: false, ..self }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::cell::RefCell;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn takes_apart_what_is_typed() {
        let home = store::home();
        let check = |value: &str, base: &str, dir: &Path, start: &str, bare: bool| {
            let want = Typed { base, dir: dir.to_path_buf(), start, bare };
            assert_eq!(typed(value), want, "{value:?}");
        };
        check("", "~/", &home, "", true);
        check("ac", "~/", &home, "ac", true);
        check("~", "~/", &home, "", false);
        check("~/", "~/", &home, "", false);
        check("~/src/ac", "~/src/", &home.join("src"), "ac", false);
        // As `expand_tilde` reads it when the project's added.
        check("~ac", "~/", &home, "ac", false);
        check("/", "/", Path::new("/"), "", false);
        check("/mnt/c", "/mnt/", Path::new("/mnt"), "c", false);
        check("./ac", "./", Path::new("."), "ac", false);
        check("src/ac", "src/", Path::new("src"), "ac", false);
        // The same folder however it's typed, so it's read once.
        assert_eq!(typed("/mnt//c/x").dir.as_os_str(), "/mnt/c");
    }

    #[test]
    fn lists_repositories_first_and_hidden_folders_once_a_dot_is_typed() {
        let l = listing(&["zoo", "Accounts", "*web", "*acme", ".config", "*.dotfiles", "acorn"]);
        let names = |start: &str| -> Vec<&str> {
            l.starting(start).into_iter().map(|f| f.name.as_str()).collect()
        };
        assert_eq!(names(""), ["acme", "web", "Accounts", "acorn", "zoo"]);
        assert_eq!(names("AC"), ["acme", "Accounts", "acorn"]);
        assert_eq!(names("."), [".dotfiles", ".config"]);
        assert!(names("c").is_empty());
    }

    /// What `read` finds in `dir`, and what it said on the way.
    fn reads(dir: &Path, limit: Duration) -> (Result<Listing, String>, Vec<Listing>) {
        let so_far = RefCell::new(Vec::new());
        let got = read(dir, &store::home(), false, limit, |l| so_far.borrow_mut().push(l.clone()));
        (got, so_far.into_inner())
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = store::state_dir().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const LONG: Duration = Duration::from_secs(60);

    #[test]
    fn reads_the_names_first_then_the_marks_then_where_links_lead() {
        let dir = scratch("read");
        for d in ["acme/.git", "linked-git", "notes", "worktree", "elsewhere/.git"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        symlink("../elsewhere/.git", dir.join("linked-git/.git")).unwrap();
        std::fs::write(dir.join("worktree/.git"), "gitdir: ../acme/.git/worktrees/x\n").unwrap();
        std::fs::write(dir.join("a-file"), "").unwrap();
        symlink("elsewhere", dir.join("to-a-repo")).unwrap();
        symlink("a-file", dir.join("to-a-file")).unwrap();
        symlink("nowhere", dir.join("to-nothing")).unwrap();
        symlink("loop-b", dir.join("loop-a")).unwrap();
        symlink("loop-a", dir.join("loop-b")).unwrap();
        symlink(".", dir.join("to-itself")).unwrap();
        let (got, so_far) = reads(&dir, LONG);
        let folders = ["*acme", "*elsewhere", "*linked-git", "notes", "worktree"];
        assert_eq!(so_far.len(), 2);
        let plain: Vec<&str> = folders.iter().map(|f| f.trim_start_matches('*')).collect();
        assert_eq!(so_far[0], Listing { links: false, ..listing(&plain) });
        assert_eq!(so_far[1], Listing { links: false, ..listing(&folders) });
        assert_eq!(got, Ok(listing(&[&folders[..], &["*to-a-repo", "to-itself"]].concat())));
    }

    #[test]
    fn a_read_stops_at_its_limits_and_says_so() {
        let dir = scratch("cut");
        std::fs::create_dir(dir.join("acme")).unwrap();
        let (got, _) = reads(&dir, Duration::ZERO);
        assert!(got.unwrap().cut);
        for n in 0..=MOST {
            std::fs::write(dir.join(n.to_string()), "").unwrap();
        }
        let (got, _) = reads(&dir, LONG);
        assert!(got.unwrap().cut);
        for n in 0..10 {
            std::fs::remove_file(dir.join(n.to_string())).unwrap();
        }
        let (got, _) = reads(&dir, LONG);
        assert_eq!(got, Ok(listing(&["acme"])));
    }

    #[test]
    fn says_why_a_folder_cannot_be_read() {
        let dir = scratch("errors");
        let (got, _) = reads(&dir.join("gone"), LONG);
        assert_eq!(got, Err(format!("{} isn't there", dir.join("gone").display())));
        std::fs::write(dir.join("file"), "").unwrap();
        let (got, _) = reads(&dir.join("file"), LONG);
        assert_eq!(got, Err(format!("{} isn't a folder", dir.join("file").display())));
        let shut = dir.join("shut");
        std::fs::create_dir(&shut).unwrap();
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads it all the same.
        if std::fs::read_dir(&shut).is_err() {
            let (got, _) = reads(&shut, LONG);
            assert!(
                got.unwrap_err().ends_with("can't be read (no permission): type the path in full")
            );
        }
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn names_the_field_could_not_show_are_counted_not_listed() {
        let dir = scratch("names");
        for name in
            ["plain", "two words", "back\\slash", "~", "caf\u{e9}", "heart \u{2764}\u{fe0f}"]
        {
            std::fs::create_dir(dir.join(name)).unwrap();
        }
        let odd = ["esc\u{1b}[31m", "new\nline", "turned\u{202e}round", "hid\u{200b}den"];
        for name in odd {
            std::fs::create_dir(dir.join(name)).unwrap();
        }
        // macOS's file system takes no such name.
        let latin1 = std::fs::create_dir(dir.join(std::ffi::OsStr::from_bytes(b"caf\xe9"))).is_ok();
        let (got, _) = reads(&dir, LONG);
        let got = got.unwrap();
        assert_eq!(got.unnamed, odd.len() + usize::from(latin1));
        assert_eq!(got.folders.len(), 6);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]

        /// A folder filled in is the one that's added and the one listed next, whatever its name:
        /// spaces at its ends too, which the form trims from a value's.
        #[test]
        fn a_folder_filled_in_is_the_one_named(name in "[ ~.a-zé\\\\👩\u{200d}💻]{1,8}") {
            prop_assume!(untrusted::shows(&name) && name != "." && name != "..");
            let mut form = Form::new(FormKind::Project, "", vec![field(String::new())]);
            let got = Listing { folders: vec![Folder { name: name.clone(), repo: false }], ..Listing::default() };
            let dir = store::home();
            form.folders = Some(Box::new(Folders { dir, got: Some(Ok(got)), shown: vec![name.clone()] }));
            form.fields[0].list.at = Some(0);
            form.fields[0].value = fills(&form, KeyCode::Tab).unwrap();
            prop_assert_eq!(expand_tilde(&form.value(PATH)), store::home().join(&name));
            prop_assert_eq!(typed(&form.fields[0].value).dir, store::home().join(&name));
        }
    }

    #[test]
    fn leaves_alone_the_folders_macos_asks_about_until_the_path_goes_in() {
        let home = Path::new("/Users/tester");
        let check = |folder: &str, dir: &str| asks(Path::new(folder), Path::new(dir), home);
        assert!(check("/Users/tester/Documents", "/Users/tester"));
        assert!(check("/Users/tester/downloads", "/Users/tester"));
        // A link in the home folder that leads into one.
        assert!(check("/Users/tester/Documents/acme", "/Users/tester"));
        assert!(check("/Users/tester/Documents/acme", "/Users/tester/Desktop"));
        assert!(!check("/Users/tester/Documents/acme", "/Users/tester/Documents"));
        assert!(!check("/Users/tester/src", "/Users/tester"));
        assert!(!check("/Users/tester", "/Users"));
        // Each drive is asked about on its own.
        assert!(check("/Volumes/Backup", "/Volumes"));
        assert!(!check("/Volumes/Backup/acme", "/Volumes/Backup"));
        assert!(!check("/opt/acme", "/opt"));
    }
}
