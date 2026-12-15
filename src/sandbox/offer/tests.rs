use super::*;
use crate::sandbox::cage::{Mount, config_layout};

/// A config folder with some of the known entries, a file and a folder of the user's that the
/// offer doesn't know, and a link.
fn user_folder(name: &str) -> PathBuf {
    let cfg = crate::store::scratch::dir().join(name);
    std::fs::create_dir_all(cfg.join("agents")).unwrap();
    std::fs::create_dir_all(cfg.join("plugins")).unwrap();
    std::fs::write(cfg.join("settings.json"), "{\"model\":\"opus\"}").unwrap();
    std::fs::write(cfg.join(".credentials.json"), "{}").unwrap();
    std::os::unix::fs::symlink("../dotfiles/skills", cfg.join("skills")).unwrap();
    cfg
}

/// The offer makes exactly the known entries that are absent, each empty as the CLI reads it,
/// and leaves what's there as it was; made, every known entry gets a mount at the next start.
#[test]
fn yes_makes_exactly_the_absent_entries_and_each_is_covered() {
    let cfg = user_folder("offer-yes");
    let absent = absent(&cfg).unwrap();
    assert!(!absent.contains(&"agents") && !absent.contains(&"settings.json"));
    // A link is there, whether it leads anywhere or not.
    assert!(!absent.contains(&"skills"));
    let mut want = known();
    want.retain(|n| !["agents", "settings.json", "skills"].contains(n));
    assert_eq!(absent, want);
    assert!(absent.contains(&"ide") && absent.contains(&"history.jsonl"));
    make(&cfg, &absent).unwrap();
    assert_eq!(super::absent(&cfg).unwrap(), Vec::<&str>::new());
    let read = |n: &str| std::fs::read_to_string(cfg.join(n)).unwrap();
    assert_eq!(read("settings.json"), "{\"model\":\"opus\"}", "the user's own was changed");
    assert_eq!(read("CLAUDE.md"), "");
    assert_eq!(read("history.jsonl"), "");
    let bindings: serde_json::Value = serde_json::from_str(&read("keybindings.json")).unwrap();
    assert_eq!(bindings, serde_json::json!({"bindings": []}));
    for n in ["commands", "rules", "output-styles", "projects", "todos", "ide"] {
        assert!(cfg.join(n).is_dir(), "{n}");
        assert_eq!(std::fs::read_dir(cfg.join(n)).unwrap().count(), 0, "{n}");
    }
    // The user's alone, whatever the umask lets through.
    use std::os::unix::fs::PermissionsExt;
    for n in &absent {
        let mode = std::fs::metadata(cfg.join(n)).unwrap().permissions().mode() & 0o777;
        let want = if cfg.join(n).is_dir() { 0o700 } else { 0o600 };
        assert_eq!(mode, want, "{n}: {mode:o}");
    }
    assert!(std::fs::symlink_metadata(cfg.join("skills")).unwrap().file_type().is_symlink());
    // At a start, every known entry is covered: read-only, the clone's own, or hidden.
    let links = links(&cfg).unwrap();
    std::fs::create_dir_all(cfg.parent().unwrap().join("dotfiles/skills")).unwrap();
    let own = cfg.parent().unwrap().join("offer-yes-own");
    let mounts = config_layout(&cfg, &own, &own.join("seeded.json"), &links).unwrap();
    for n in known() {
        let to = |m: &Mount| match m {
            Mount::Bind { to, .. } | Mount::ReadOnly { to, .. } => to.clone(),
            Mount::Empty { at } => at.clone(),
        };
        // The user's link is mounted where it leads.
        let at =
            if n == "skills" { cfg.parent().unwrap().join("dotfiles/skills") } else { cfg.join(n) };
        assert!(mounts.iter().any(|m| to(m) == at), "{n} isn't covered");
    }
}

/// Nothing in the way is replaced: an entry made meanwhile, a file where a folder goes or a link
/// to somewhere else, refuses the offer, naming it, and stays as it was.
#[test]
fn anything_in_the_way_refuses_and_stays() {
    let cfg = user_folder("offer-in-the-way");
    let absent = absent(&cfg).unwrap();
    std::fs::write(cfg.join("commands"), "a file of the user's").unwrap();
    std::os::unix::fs::symlink("/etc/passwd", cfg.join("CLAUDE.md")).unwrap();
    let why = make(&cfg, &absent).unwrap_err();
    assert!(why.contains("CLAUDE.md") && why.contains("something is there now"), "{why}");
    assert_eq!(std::fs::read_link(cfg.join("CLAUDE.md")).unwrap(), Path::new("/etc/passwd"));
    let rest: Vec<&str> = absent.iter().copied().filter(|n| *n != "CLAUDE.md").collect();
    let why = make(&cfg, &rest).unwrap_err();
    assert!(why.contains("commands") && why.contains("something is there now"), "{why}");
    assert_eq!(std::fs::read_to_string(cfg.join("commands")).unwrap(), "a file of the user's");
}

/// The links the folder holds, by name and what each says, whatever they lead to.
#[test]
fn the_folders_links_are_listed_as_they_say() {
    let cfg = user_folder("offer-links");
    std::os::unix::fs::symlink("/nowhere", cfg.join("gone")).unwrap();
    assert_eq!(
        links(&cfg).unwrap(),
        [("gone".into(), "/nowhere".into()), ("skills".into(), "../dotfiles/skills".into())]
    );
    assert!(links(&cfg.join("missing")).is_err());
    assert_eq!(shown("ide"), "ide/");
    assert_eq!(shown("settings.json"), "settings.json");
}
