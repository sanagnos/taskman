# taskman guide

Everything beyond the [README](../README.md)'s quick start: setting projects and accounts up, the keys, worktrees and stacked tickets, agents, the `taskman` commands, Local files, Codex and how it all works. Why things are built the way they are is in [design.md](design.md).

- [Install](#install): [platforms](#platforms), [updates](#updates), [by hand](#from-a-release-by-hand), [from source](#from-source), [uninstall](#uninstall)
- [First run](#first-run) and [Set up](#set-up): projects, trackers and accounts
- [Use](#use): keys, [the prefix](#another-prefix), [panels](#panels), [copying](#copying-text), [links](#links)
- [Continuing a session in another terminal](#continuing-a-session-in-another-terminal-taskman-resume)
- [Worktrees](#worktrees), [stacked tickets](#stacked-tickets) and [closing tickets](#closing-a-ticket)
- [Agents](#agents)
- Commands: [`taskman status`](#sessions-read-their-ticket-taskman-status), [`taskman add`](#adding-tickets-from-a-shell-or-a-session-taskman-add), [`taskman close`](#closing-tickets-from-a-shell-or-a-session-taskman-close), [`taskman title`](#setting-a-tickets-title-from-a-shell-or-a-session-taskman-title)
- [Local files](#local-files-tickets-without-an-account), [GitHub Issues](#github-issues-the-repositorys-own-issues) and [Codex sessions](#codex-sessions)
- [How it works](#how-it-works) and [when Claude Code or Codex changes](#when-claude-code-or-codex-changes)

## Install

The [README](../README.md#install) has the quick install. The details:

### Platforms

Prebuilt releases cover macOS (Apple Silicon and Intel) and Linux on x86_64 and arm64 (aarch64), WSL included. Linux has two builds for each: one for glibc 2.34 or newer (Ubuntu 22.04, Debian 12, Fedora 35, RHEL 9 and later), and a static one built with musl that runs on any Linux, such as Alpine or a distribution with an older glibc (Amazon Linux 2, Debian 11, Ubuntu 20.04). The install script picks the glibc build where glibc is new enough and the musl one elsewhere, and `taskman update` keeps to the build that's installed. Elsewhere, such as 32-bit ARM, build it [from source](#from-source). There's no native Windows build: use WSL.

The install script picks the build for your machine and downloads the latest release into `~/.local/bin` (`TASKMAN_BIN_DIR` changes it). The download must match the release's `SHA256SUMS` and the new binary must run before it replaces an installed one; otherwise nothing changes. When the GitHub CLI (`gh`) is installed and logged in, the script also verifies the release's attestation (`gh attestation verify`), which shows the repository's release workflow built the archive, run from that release's tag on GitHub's own runners, and installs nothing if that fails. Every release from v0.1.0 on has one, so a release from then on without one is refused too: its archive may have been replaced. Without `gh`, or for a v0.0.x release, from before the repository was public and so without one, it says the checksum was the only check. If verification fails because gh can't reach GitHub or Sigstore (a timeout, a connection error, a busy or rate-limited server), the error says so: try again later. On a network that always blocks it, `TASKMAN_INSECURE_SKIP_ATTESTATION=1` installs on the checksum alone and prints a warning that it did; it weakens the install to what it was without `gh`, so use it only there. It then tells you anything still missing: Claude Code, or its folder on your PATH, with the line that adds it for your shell (zsh, bash, fish, or `~/.profile` for others). `TASKMAN_VERSION=vX.Y.Z` installs a specific release.

### Updates

taskman updates itself: it checks for a new release when it starts and every hour, installs it in the background, and the sidebar says `↑ restart to get vX.Y.Z`. The update applies the next time you start taskman (quit with `ctrl+a q`, then Enter; sessions resume); it never restarts on its own. A background install has stricter rules than the install script: the release must match `SHA256SUMS`, run, and have its attestation verified by `gh`, so it needs `gh` installed and logged in; and it must have the same minor version as the one running (from v0.1.x, v0.1.y installs; v0.2.0 doesn't), since before 1.0 a new minor version is a breaking release. Otherwise the sidebar only announces it: `↑ vX.Y.Z: run taskman update` when `gh` couldn't verify it (Settings → General → Updates says why), or `↑ vX.Y.Z: breaking changes` for a new minor version, where Settings → General → Updates links its notes; read them, then run `taskman update`. To install only when you choose, set Settings → General → Updates to "Only notify"; the sidebar then says `↑ vX.Y.Z: run taskman update` (`↑ run taskman update` when the version doesn't fit), and once you have, `↑ restart to get vX.Y.Z`. `TASKMAN_NO_AUTOUPDATE=1` turns off checking altogether. A copy installed with `cargo install` doesn't update itself (cargo manages its folder): the sidebar says `↑ vX.Y.Z available`, and you update by running the same `cargo install` again. `taskman update` says so too, and replaces cargo's copy with the release only with `--force`. A build of your own from a checkout (`cargo build`, or `cargo install --root` into a folder other than cargo's own) is a development build wherever it's put, and so is one a package manager built: it only announces a release, `taskman update` says to update it the way it was installed, and `taskman uninstall` leaves it alone. `taskman update` also says whether it verified the attestation, or why the checksum was the only check. As with the install script, a release from v0.1.0 on without an attestation is refused when `gh` can check. `TASKMAN_INSECURE_SKIP_ATTESTATION=1` skips the attestation for `taskman update` too, as for the install script, and warns that it did; the background then installs nothing, and Settings → General → Updates says so while it's set.

To go back to an earlier release, say after a breaking one, set Settings → General → Updates to "Only notify" (`"auto_update": false` in the config file) and install it with the install script: `curl -fsSL https://raw.githubusercontent.com/sanagnos/taskman/main/scripts/install.sh | TASKMAN_VERSION=vX.Y.Z bash`. With `gh` logged in, v0.1.26 isn't installed this way: its attestation was signed from `main`, not from its tag as every other release's is, and the script says so when it refuses it. A release that changed the saved state's format may have left files the earlier one refuses to read; its notes say what changed.

### From a release, by hand

What the quick install does, step by step. Pick your build and download it with the release's checksums:

```bash
target=aarch64-apple-darwin     # Intel Mac: x86_64-apple-darwin; Linux or WSL: x86_64-unknown-linux-gnu, or aarch64-unknown-linux-gnu on ARM; Alpine or glibc before 2.34: -musl in place of -gnu
cd "$(mktemp -d)"
curl -fsSLO https://github.com/sanagnos/taskman/releases/latest/download/SHA256SUMS
archive="$(grep -o "taskman-v[0-9.]*-$target.tar.gz" SHA256SUMS)"
curl -fsSLO "https://github.com/sanagnos/taskman/releases/latest/download/$archive"
```

Check the download against its checksum, then unpack the binary into `~/.local/bin`. The archive also holds taskman's license files and `LICENSE-THIRD-PARTY`, the notices of the open-source code built into it, which `taskman --licenses` prints from any installed copy:

```bash
grep " $archive\$" SHA256SUMS | shasum -a 256 -c     # Linux: sha256sum -c instead of shasum -a 256 -c
mkdir -p ~/.local/bin && tar xzf "$archive" -C ~/.local/bin taskman
```

To check it was built by the repository's release workflow too, not only that it matches the release's checksum, verify its attestation with the GitHub CLI: `gh attestation verify "$archive" --repo sanagnos/taskman --cert-identity-regex '^https://github\.com/sanagnos/taskman/\.github/workflows/release\.yml@refs/tags/vX\.Y\.Z$' --deny-self-hosted-runners`, with the release's version for `X`, `Y` and `Z`.

Then check it runs with `taskman --version`. If the shell can't find it, put `~/.local/bin` on your PATH, then open a new terminal. `echo $SHELL` says which shell you use: for zsh, `echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc`; for bash, the same line into `~/.bashrc` on Linux and WSL, and on macOS into the first of `~/.bash_profile`, `~/.bash_login` and `~/.profile` you have, else `~/.bash_profile`; for fish, `fish_add_path ~/.local/bin`.

It updates itself like the quick install does (see [Updates](#updates)), or run `taskman update`. Your projects, tickets and accounts are kept.

### From source

Needs Rust 1.88 or newer (through rustup) and a C compiler for the build.

```bash
# macOS: the command line tools, for the C compiler
xcode-select --install                     # skip if the command line tools are installed

# Linux / WSL (Ubuntu): the C compiler
sudo apt update && sudo apt install -y build-essential

# Both: Rust through rustup's own installer, then taskman
curl https://sh.rustup.rs -sSf | sh -s -- -y && . ~/.cargo/env
cargo install --locked --git https://github.com/sanagnos/taskman
```

Run the same command again to update. Or build from a clone: `cargo install --locked --path .`, with the Rust that `rust-toolchain.toml` names, which rustup installs. taskman isn't on crates.io yet: it builds with a fork of `vt100` that keeps links, which a published crate can't depend on.

### Uninstall

`taskman uninstall` removes taskman in one step. Before it, while taskman runs, `taskman close --merged` closes every merged ticket and removes the worktrees taskman created for them where nothing would be lost. Then quit taskman (`ctrl+a q`, then Enter): the command refuses while taskman runs, as its sessions would carry on.

It lists what it will remove, then asks two questions, each No unless you answer yes. First, **"Remove taskman (the program)?"**: no stops there, and nothing is removed. Then, **"Also remove your projects, accounts, saved state and tokens?"**: no keeps them where they are, and a reinstall picks up where you left off. Where there's no terminal to ask in, pass the answers: `--yes` removes the program only, and `--yes --purge` your data and tokens too. `--purge` alone asks once, about both.

**The program** goes when it's the install script's copy (or one `taskman update` installed). A copy installed with cargo or Homebrew, a development build, or one in a folder taskman can't write to stays, and the command says how to remove it (`cargo uninstall taskman-app` for cargo). The program can remove itself while it runs: Linux and macOS keep a running program's file until it ends.

Your data and tokens go together, with `--purge` or yes to the second question, so no account is left pointing at a token that's gone:

- **Accounts and settings:** `~/.config/taskman` (`$XDG_CONFIG_HOME/taskman` if that's set), with the tokens the account form saved in files there. With `TASKMAN_CONFIG`, that file, and only the token files its accounts read in the `tokens` folder beside it.
- **Projects, tickets and session state:** `~/.local/state/taskman` (`$XDG_STATE_HOME/taskman` if that's set), with the sessions' status files, the inbox and `panics.log`.
- **Tokens in the keychain** that its accounts read, saved through the account form.

It never follows a link: one inside those folders is removed, not what it leads to, and when one of the folders or files is itself a link, `--purge` refuses and says which. It removes only full paths: an empty or relative `XDG_STATE_HOME` or `XDG_CONFIG_HOME` counts as unset, and a relative `TASKMAN_CONFIG`, which names a different file in each folder, makes `--purge` refuse. A file an account's own `cmd:` reads is yours and stays.

What stays, because it's yours, and the command lists it:

- Your repositories and branches.
- The worktrees taskman made that are still there, each with the command that removes it (`git -C <repository> worktree remove <path>`), for once you've kept what you need from it. When a project put them in the repository's folder, taskman added a `# taskman worktrees` line and the folder under it to `.git/info/exclude`; delete both if you like.
- The sessions' conversations in `~/.claude` and `~/.codex`, which belong to Claude Code and Codex.
- **Lines you added yourself** to your shell's startup file: an `export …_TOKEN=` or `export …_API_KEY=` line, and the PATH line the install script suggested (it never writes one). fish keeps them in variables instead: a token you set with `set -Ux`, and the folder `fish_add_path` added to `$fish_user_paths`; the command prints the line that takes the folder out. A `fish_add_path` line in `~/.config/fish/config.fish`, if you put one there, adds the folder back in each new shell: remove it too.

To remove the data later, once the program is gone, or to remove taskman by hand (quit it first):

- **The program:** `rm ~/.local/bin/taskman` for the install script's copy (or wherever `TASKMAN_BIN_DIR` put it; `command -v taskman` says where), or `cargo uninstall taskman-app` for a cargo install.
- **Accounts, settings and tokens in files:** `rm -r ~/.config/taskman` (`$XDG_CONFIG_HOME/taskman` if that's set), or the file `TASKMAN_CONFIG` names and the `tokens` folder beside it.
- **Projects, tickets and session state:** `rm -r ~/.local/state/taskman` (`$XDG_STATE_HOME/taskman` if that's set).
- **Tokens in the keychain:** on macOS, `while security delete-generic-password -s taskman >/dev/null 2>&1; do :; done` deletes them one by one until none is left; on Linux, `secret-tool clear service taskman`.

## First run

Start `taskman`, press `ctrl+a P` and enter the path of a folder you work in, a repository or not. Then press `ctrl+a n` to add an agent: a session in that folder. Claude Code asks once per repository you haven't trusted in it whether to trust it, and Codex asks too; answer in the pane, where the session shows as needing you until you do. To work on tickets, connect Jira or Linear in the same form or later in the project's settings (`ctrl+a ,`): enter the site or workspace, sign in on the spot if you have no account for it yet, and pick the Jira project or Linear team from the list taskman finds. Or pick Local files to keep tickets as markdown files in the project, with no account (see [Local files](#local-files-tickets-without-an-account)), or GitHub Issues to work on the repository's own issues through `gh` (see [GitHub Issues](#github-issues-the-repositorys-own-issues)). Setup details are below.

The prefix is `ctrl+a` (`ctrl+a a` sends a literal one). Use tmux or screen with `ctrl+a`? Change it in Settings (see [Another prefix](#another-prefix)).

## Set up

Everything is set up in **Settings** (`ctrl+a ,`). The list on the left has **General** (the prefix key, updates, sleeping, scrollback, the theme, notifications and a limit on each CLI's usage, on one page), then the projects, the accounts and **Help & feedback**; the selected one's settings are on the right. ↑/↓ choose, Enter edits, Enter again saves, `ctrl+d` deletes, Esc goes back. `ctrl+a P` and `ctrl+a A` open it on a new project or a new account. In a window too short for a form, here or in the Add form, the form scrolls to keep the field you're on in view, with its error and keys below it; in a narrow one, each value and its hint go under the label.

In this and every form, Tab and ↑/↓ move between fields and ←/→ change a choice (shown in `‹ ›`). In a text field, ←/→ move the cursor, Home and End go to the start and end, ctrl+←/→ (or alt+←/→) move a word, Backspace and Delete delete before and after the cursor, ctrl+w deletes the word before it and ctrl+u clears the field; typing and pasting go in at the cursor. A token's field takes the same keys, but its word moves go to its start and end.

**Help & feedback**, last in the list, opens the guide and the repository's issue forms on GitHub: **Report a bug**, **Request a feature**, and **Report it privately** for a security problem (a private security advisory). The bug form comes filled in with what taskman knows: its version, the Claude Code or Codex version, the OS and the terminal with its size; the page says what before you open it. Enter opens the link in your browser and `c` copies it. Over SSH, or with no browser to open, Enter copies the link and shows it on the page instead.

A **project** is one folder: usually a repository's main checkout, but any folder works. Adding one takes only its path. Without a tracker it has agents only; pick Jira or Linear under **Tracker** to add tickets, and the form asks, in this order, for the site, the account to sign in with, then the project or team its tickets are in. Local files asks only for its folder and prefix (see [Local files](#local-files-tickets-without-an-account)), and GitHub Issues only for the prefix (see [GitHub Issues](#github-issues-the-repositorys-own-issues)). The project's page also says whether its tickets get a PR panel and which GitHub repo it reads (`acme/web`), and if not, why: `gh` missing or logged out, no GitHub remote, or not a git repository. The repo is the one `gh` picks from the git remotes; in a fork with `origin` and `upstream` that is `upstream` unless you run `gh repo set-default` in the repo. Deleting a project closes its tickets; the folder, worktrees and branches stay.

- **Site** (Jira): `your-site.atlassian.net`. Jira Cloud only: Data Center and Server aren't supported yet, and taskman says so when it can tell, which it can't for one under a path, such as `example.com/jira`. **Workspace** (Linear): the part after `linear.app/`.
- **Account:** the credentials the project uses. A saved account that fits (the same Linear workspace, or your Jira account) is picked for you; ←/→ picks another or **+ new account**. With + new account, the account's own fields show in the same form: **Email** (Jira), **Keep in**, and **Token** or **Read from** (see the accounts below). Saving the project saves the account too, once its connection test passes or you press Enter again to save anyway. The picker shows who each account is and a short source (`you@example.com · cmd:op`); two accounts that would look the same show their whole sources, cut in the middle to fit.
- **Project** (Jira) or **Team** (Linear): where the project's tickets are. Once the form can sign in, which it tries when you leave the token field (or right away with a saved account), it lists the Jira projects or Linear teams the account can see, with their keys and names. Type to narrow the list by key or name, ↑/↓ to pick (past the top, ↑ moves to the field above; past the bottom, ↓ moves to the next field, or stays on the last entry when this is the form's last field); the only one is picked for you. Its key is the **ticket prefix**: the letters before the number in ticket keys (`ENG` in `ENG-12`), a shortcut so typing `12` adds `ENG-12`, and what the Add form lists open issues by. Full keys and links work whatever it says. If the list can't load (no permission to list projects, network down), the field says why, and you can type the key by hand; a key the list doesn't have asks you to press Enter again to save it anyway.
- **Ticket prefix** (GitHub Issues, Local files): the same shortcut, typed, and suggested for you (see their sections).

Under **Worktrees**, a project with a tracker in a git repository says how its new tickets get their worktrees (see [Worktrees](#worktrees)):

- **New tickets:** create a worktree for each (the default), or don't. It is the Add form's default; you can change it per ticket there. If your workflow makes its own worktrees, set "Don't create" once here.
- **Branch:** `{tracker}` (the default) is the tracker's own name: Linear's branch name (what "Copy git branch name" gives, like `you/eng-52-fix-login`), or `ENG-52-fix-login` for Jira, whose links need the key in capitals, and GitHub Issues. Or your team's convention, with `{KEY}`, `{key}` and `{slug}` (the title): `feature/{KEY}-{slug}`. It must include the key, so the tracker and taskman can link the branch. While it's focused, the presets are listed under it: ↑/↓ highlight one and Enter puts it in the field, to save or change.
- **Folder:** beside the repository (the default, `~/src/acme-web-ENG-52`), or inside it like Claude Code's own `claude --worktree` (`~/src/acme-web/.claude/worktrees/ENG-52`). Inside, taskman adds the folder to `.git/info/exclude` so it doesn't show as untracked; your `.gitignore` is left alone.

An **account** is a set of credentials: a provider, an email (Jira) and where the token comes from.

- **Jira:** an API token (id.atlassian.com → Security → API tokens) belongs to you and works on every site you can reach, so one Jira account can serve all your Jira projects.
- **Linear:** a personal API key (Settings → Security & access → Personal API keys) belongs to one workspace, so each workspace gets its own account. Saving one checks the key works and belongs to the workspace entered. A second workspace's suggested variable is its own (`env:LINEAR_API_KEY_<WORKSPACE>`) so two workspaces never share a key by accident.

taskman never saves a token in config.json, only where to read it from. On macOS, and on Linux with a desktop keyring, **Keep in** starts on **Keychain**: paste the token into **Token** (it shows as dots) and saving puts it in your keychain and saves only `keychain:jira-1`. Where there's no keychain (WSL, a server), Keep in starts on **File** instead: saving writes the token to a file only you can read, `~/.config/taskman/tokens/jira-1` (the account's id), and saves only the command that reads it, `cmd:cat '/home/you/.config/taskman/tokens/jira-1'`. Either way, the form forgets the token once it's there; to replace it, paste a new one on the account's Settings page. Pick **Variable or command** instead and **Read from** says where to read the token: `env:JIRA_API_TOKEN` reads an environment variable (`$JIRA_API_TOKEN` works too and is saved as `env:JIRA_API_TOKEN`), `cmd:op read op://vault/jira/token` runs a command (a password manager, say). Read from refuses anything else, so a token pasted there is never saved; an account an older version saved with the token itself says so on its Settings page, and its tracker panels say what to change. A command runs once, in the background and without a terminal, so it can't ask for a password there (a password manager's own window is fine); after 60 s it gives up. Saving an account tests the connection (a Jira account against its site, or the project's). Accounts are added with a project, or on their own under Settings' **+ new account** (`ctrl+a A`); a saved account is edited or deleted on its own page there. An account a project uses can't be deleted until no project does; deleting one whose token is in the keychain offers `d` to delete the token there too. Deleting one whose token is in a file leaves the file: `rm ~/.config/taskman/tokens/jira-1` removes it. Accounts live in `~/.config/taskman/config.json`.

### Storing a token

Make the token first. Jira: [id.atlassian.com → Security → API tokens](https://id.atlassian.com/manage-profile/security/api-tokens), Create API token. Linear: Settings → Security & access → Personal API keys, at `https://linear.app/<workspace>/settings/account/security`, where `<workspace>` is the part after linear.app/ in your workspace's address. The account form shows the page's address, with the workspace you typed. Paste the token only into taskman's Token field, your keychain or your password manager, never into a chat with Claude: a chat would send it to the model.

- **Your keychain, through the account form,** the simplest: leave Keep in on Keychain and paste the token. taskman hands it to `security` (macOS Keychain) or `secret-tool` (Linux: GNOME Keyring or KWallet) on its input, never on a command line, where other programs could see it, and reads it back to check. It's saved as the item `taskman` / `jira-1` (the account's id), which Keychain Access or Seahorse shows. If macOS asks whether `security` may use the item, choose Always Allow. On Linux the keyring must be unlocked, as it is once you've logged in to the desktop; `secret-tool` comes in the package `libsecret-tools` on Debian and Ubuntu, and taskman offers the keychain only when it finds it working. WSL usually has none; there the form offers a file instead.
- **A private file, through the account form,** where there's no keychain (WSL, a server): Keep in starts on File; paste the token. It's written to `~/.config/taskman/tokens/<account id>` (beside config.json, or beside the file `TASKMAN_CONFIG` names), the folder readable by you only (0700) and the file too (0600) from the moment they're made, and the account reads it with `cmd:cat '<that path>'`. No restart is needed, and the token isn't in any process's environment, though a session runs as you and could read the file. taskman refuses a folder others can open, saying how to fix it (`chmod 700 …`), and never writes through a link. To remove a token, delete its file.
- **A password manager's command line,** if you use one: pick Variable or command, then Read from `cmd:op read op://Private/Jira/credential` for 1Password (the app's Copy Secret Reference gives the exact `op://` path), or `cmd:pass show taskman/jira` for `pass`. It must work without a terminal: a desktop app's unlock window is fine, a password typed in the terminal isn't.
- **An environment variable,** in a plain file: anything you run can read it, every session included. Add the line to your shell's startup file, creating it if it doesn't exist. `echo $SHELL` says which shell you use: for `/bin/zsh` the file is `~/.zshrc` (zsh is macOS's default since Catalina, and Oh My Zsh changes nothing, as `~/.zshrc` loads it); for `/bin/bash` it's `~/.bashrc` on Linux and WSL, and on macOS the first of `~/.bash_profile`, `~/.bash_login` and `~/.profile` you have, else a new `~/.bash_profile` (bash there reads only the first it finds, so a new `~/.bash_profile` would hide your `~/.profile`):

  ```bash
  export JIRA_API_TOKEN='paste-the-token-here'
  ```

  Or, to type the token without it showing or going into your shell's history, run this in bash, with your startup file in place of `~/.bashrc`, and paste the token at the prompt:

  ```bash
  read -rsp 'Jira token: ' t && printf "\nexport JIRA_API_TOKEN='%s'\n" "$t" >> ~/.bashrc && unset t
  ```

  Then open a new terminal and start taskman there: one opened before doesn't have the variable. Read from: `env:JIRA_API_TOKEN`. Keep that file out of any dotfiles repository you share. Replace `JIRA_API_TOKEN` with `LINEAR_API_KEY` (or `LINEAR_API_KEY_ACME` for a second workspace) for a Linear key.

taskman reads the token when it starts and again when you save the account. After changing a token in your password manager, save the account again (Settings, the account, Enter) and it's read anew; after changing an environment variable, quit taskman and start it from a new terminal, which has the new value.

### A private CA

If your tracker's certificate comes from a company's own CA, or a proxy on your network re-signs connections, add that CA to the system's certificate store, as for any other tool, then restart taskman, which reads the store once. Jira and Linear connections trust the store as well as a bundled copy of Mozilla's list: on Linux, the file your distribution keeps (`/etc/pki/tls/certs/ca-bundle.crt` on RHEL and Fedora, `/etc/ssl/certs/ca-certificates.crt` on Debian and Ubuntu); on macOS, the certificates your keychains trust.

Without access to the store, set `SSL_CERT_FILE` to a PEM file holding the CA, or `SSL_CERT_DIR` to a folder of them, in the environment taskman starts in. They replace what's trusted: Jira and Linear connections trust only what they hold, with neither the store nor the bundled list. So a file with just your CA won't reach a public tracker such as Linear, while a copy of the system's bundle with your CA added does both. If they yield no certificates between them (`SSL_CERT_FILE` set empty, a file that's missing or isn't a regular one, or over 5 s to read), nothing is trusted, and the error says why. Sessions inherit them, so tools in a session that read these variables, such as `gh`, read them too. Restart taskman after changing them.

With neither set, a store that takes over 5 s to read leaves only the bundled list. A certificate that isn't trusted says so, with the host. `taskman update` and the background updater trust only the bundled list, and fall back to `gh` when that fails; `gh` and the install script's `curl` read the system's store and these variables themselves.

## Use

Press `ctrl+a n` (just `n` while the list is empty) to add a ticket to the current project (the one whose header you last clicked, else the selected card's; the form opens on Agent; typing a number, a key or a link switches it to Ticket): a number (`52` becomes `ENG-52`), a key, or a link. Its session starts in the ticket's own worktree (see [Worktrees](#worktrees)). In a project without a tracker, `ctrl+a n` adds an agent. From a shell, or from an agent, `taskman add 52` does the same without switching to it (see [taskman add](#adding-tickets-from-a-shell-or-a-session-taskman-add)). Every key goes to the session except after the `ctrl+a` prefix (and `ctrl+z`, which would suspend the session with no way to resume it, and `ctrl+c` or `Esc` while text is selected). Pressing `ctrl+a` shows a menu of the everyday command keys, a row for each kind: New, Go to, This ticket, Open, Session, Look back, Panels and General. `ctrl+a ?` (Help) lists every key in the same groups and explains each. The keys, in that order (with the default prefix):

| Keys | Action |
|---|---|
| `ctrl+a n` | add a ticket or an agent |
| `ctrl+a P` / `A` | new project / new account |
| `ctrl+a [` / `]` | switch ticket |
| `ctrl+a ctrl+a` | jump to the next ticket that needs you, else the next whose turn finished (`ctrl+a Tab` too) |
| `ctrl+a w` | list every session that needs you, oldest first, with how long, why and what it asks (see below) |
| `ctrl+a /` | find a ticket, agent or project by typing (see below) |
| `ctrl+a {` / `}` | move the selected agent or ticket up / down, then keep going (see [Sidebar](#sidebar)) |
| `ctrl+a e` / `M` | rename the selected agent (see [Agents](#agents)), or set the selected ticket's title (see [Sidebar](#sidebar)) / run the session in the main checkout when its worktree couldn't be made (see [Worktrees](#worktrees)) |
| `ctrl+a x` | close the selected ticket or agent |
| `ctrl+a o` / `p` | open the ticket / PR in your browser (a Local files ticket opens in `$EDITOR`) |
| `ctrl+a l` | the ticket's links (issue, PR, checks), then the session's, newest first: Enter opens one, `c` copies it |
| `ctrl+a R` | restart the session on the same conversation; while it's working or needs you, it asks first, as that turn or question would be cut short |
| `ctrl+a t` | continue the session in another terminal (see [taskman resume](#continuing-a-session-in-another-terminal-taskman-resume)) |
| `ctrl+a f` | fork the session into a new agent with a copy of its conversation so far (see [Forking a session](#forking-a-session)) |
| `ctrl+a d` | what the session did, newest first: a row per turn (files, commits, whether its branch reached origin, what it said) and per message it sent or got; Enter shows a row's whole text (see below) |
| `ctrl+a v` | open the session's history in `$EDITOR` |
| `ctrl+a PgUp` / `PgDn` | scroll the session's history a page, then keep going without the prefix: PgUp/PgDn a page, ↑/↓ a line, Home/End to the top or bottom, Esc back to live (see [Scrolling back](#scrolling-back)). A full-screen CLI gets the key itself |
| `ctrl+a j` / `c` / `g` / `b` | toggle the tracker panel, its comments, the PR panel; collapse the sidebar. On a ticket whose tracker or PR panel can't show (no tracker, no GitHub remote, `gh` missing or logged out), `j` or `g` says why and leaves the panel on for the tickets that have one. On an agent, `j`, `c` and `g` change the panels tickets show, and say so; its board shows while the tracker or PR panel is on |
| `ctrl+a r` / `m` | refresh now (and check GitHub again) / take the `●` off comments that were new |
| `ctrl+a z` / `Z` | fold or unfold the current project / every project: `Z` folds them all while any is open, else unfolds them all |
| `ctrl+a ,` | settings: prefix key, updates, sessions, theme, notifications, projects and accounts; help and feedback |
| `ctrl+a ~` | notices: the last 200 messages the footer showed, newest first, with how long ago; ↑/↓ and PgUp/PgDn scroll, any other key closes |
| `ctrl+a ?` / `q` | help: every key and what the sidebar's states mean / quit, once you press Enter; sessions resume at the next start |
| `ctrl+a a` | send the prefix itself to the session |

The Add form opens on Type, set to Agent; ←/→ switches it to Ticket. What you type on Type, or on any other choice, goes to the Ticket or Name field: a number, a key of the project or a link switches Type to Ticket, so `ctrl+a n` then `52` adds ENG-52, and anything else is the agent's name. To give a ticket by words of its title instead (or, on Local files, to create one), set Type to Ticket first: on a project with a tracker, the Name's hint says so. The Ticket field is the last one, below Project, Type, CLI, Worktree and Base (an agent's Name is last the same way), and lists the project's open issues under it (they are fetched when the form opens, so they are ready), those assigned to you first, and narrows the list as you type a number or words of a title: on Jira and Linear the project or team whose key is the ticket prefix (the 100 most recently updated, not done), on GitHub Issues the repository's, on Local files the board's tickets not done. Enter adds the one issue that matches. ↑/↓ highlight an issue in the list, scrolling through more than five, and Enter adds the highlighted one; typing narrows the list again and drops the highlight. ↑ on the first issue goes back to what you typed, and ↑ again moves up to Base and the fields above without picking one; ↓ stops at the last issue, since nothing is below. Tab and Shift+Tab always move between fields. The Worktree and Base above follow the ticket typed or highlighted. Elsewhere in the form, or with nothing listed, ↑/↓ move between fields. A closed issue isn't listed, but its number or key adds it.

### The waiting queue

`ctrl+a w` lists every session that asks you something, the one that has waited longest first. A row shows the key (or the agent's name) and project, how long it has waited, why (`permission` for a permission prompt, `question` for questions and plans) and what it asks for: for a permission prompt the tool and its command, path or input (`Bash: cargo test`), cut to fit, otherwise the session's message. ↑/↓ choose a row, Enter selects that session and closes the list, Esc closes it. The list follows the sessions while it's open, and with nothing that needs you `ctrl+a w` says so instead of opening, with how many finished a turn, or ended, since you looked. It doesn't answer prompts: Claude's prompts have more choices than yes and no, and one key approving across sessions would widen what a key approves. A session that has waited a minute shows its time in the sidebar in place of "needs you" (`▲ 4m`). `ctrl+a ctrl+a` still goes to the next one in the sidebar's order.

### What a session did

`ctrl+a d` lists the selected session's finished turns, newest first, a row each: how long ago it ended, how many files it changed, its newest commit (with `+1` for each more) and the first sentence of the CLI's last message of the turn, so you can catch up on a ticket at a glance without scrolling its history. A heading at the top of the message is the row's line when it sums the turn up; a label such as `**Summary**` or `## What changed` is skipped, and when a list comes next, the row shows its first item. ↑/↓ (or j/k) choose a turn, PgUp/PgDn page through them and Home/End go to the newest and the oldest. Enter opens the chosen turn under its row with the whole message, and Enter or Esc closes it again; ↑/↓ scroll through a message longer than the screen before going on to the next turn. ←/→ show the session above or below in the sidebar without leaving the list, `g` goes to the session shown, and Esc closes, leaving the selection where it was. Markdown is shown as plain text: emphasis, backticks, headings and code fences are taken out, list markers and line breaks kept. A turn that ends while it's open shows at once.

A turn during which the session's branch reached `origin` says `on origin`, from what git recorded for the branch's `origin` copy, so a dry run or a mere mention of `git push` doesn't count. It says the branch got there, not who pushed it: worktrees share that record, so a push from the main checkout or from another session counts too, and after a turn you interrupted, the next turn's row counts anything since the interrupted one began. It can also miss one: a push to another branch or remote, by URL or from a `--single-branch` clone; one in the very second the turn started; one whose branch has since moved or gone (a switch to another branch before the turn ended, `fetch --prune`, `--delete-branch`); with reflogs turned off; or if git took too long as the turn ended, as a session's hook can't wait for it. A slow repository can lose a turn's commits the same way.

In Claude Code, what sessions said to each other is in the list too, where it happened: `← lead` a message that reached this session, `→ lead` one it sent, each with its first line. They say only that: `→` that Claude Code took the message, not that the other session read it (one that's waiting for someone's approval, or hasn't arrived yet, shows only on the sender's list), and `←` that it arrived, not what it led to. `during a turn` marks a message that came while the session was working, so it didn't start that work; the first message after a turn you interrupted reads that way too. A reply addressed to where a message came from goes by that session's name, or `a session` if it never heard from there. A session chooses its own name, so anything but a plain one is shown quoted, as `session "you"`: taskman never says a message came from you. Enter shows the whole name and what the log keeps of a message, its first line up to 200 characters; the session's history has the rest. Your own prompts aren't logged. The board beside an agent shows each ticket's latest message on a row of its own, `← lead · 2m: fix the lint failure`, for an hour. Codex sessions can't message each other, so their list has turns and `on origin` only.

The hooks taskman passes write it, from the turn's end (Claude Code and Codex alike), so it starts with this version's sessions. Files count when the session edits them with its edit tools (Claude's Edit and Write, Codex's apply_patch) or commits them during the turn, so a file a shell command or a formatter wrote counts once it's committed. A turn's commits are its own: a rebase or merge onto the default branch doesn't count the commits it brings in. A session keeps its last 50 turns and its last 100 messages, through restarts of the session and of taskman, and closing the ticket or agent deletes them. All of it stays on your machine, in taskman's state folder, as plain text: what sessions say in their messages is kept there too, as a first line, so a secret on that line would be. None of it is ever put in a session's brief or in `taskman status`.

### Notifications

When a session starts needing you (a permission prompt, a question or a plan) and you're away from taskman, it shows a desktop notification: `ENG-52 needs you: a permission prompt`, or `a question`. It says the ticket's key (or the agent's name) and why, never the command or text the session asks about; `ctrl+a w` shows that. There's one per wait: Claude's reminder of the same prompt doesn't send another, and a session that goes back to work and stops again does. An approval Codex's automatic reviewer decides needs nobody, so it sends none. A session that needs you while taskman isn't the selected one also rings the terminal's bell, as before, which many terminals turn into a flash or a badge.

"Away" is what the terminal says: taskman asks it to report focus (`CSI ?1004`, which most terminals support) and notifies only while it has lost it, for the session on screen too. A terminal that never reports focus (tmux without `focus-events`) is taken as you watching, as for the bell: only sessions you aren't looking at notify. While you're in taskman nothing is sent; the sidebar and `ctrl+a w` show who waits.

How it's shown, under **Notify when you're away** in Settings → General, or `"notify"` in the config file:

- **Desktop or terminal** (`"auto"`, the default): in iTerm2, WezTerm, Ghostty and kitty, the terminal's own notification (OSC 9), which brings that window back when clicked; over SSH the same, so it reaches your machine rather than the server's. Otherwise the desktop's: `terminal-notifier` if installed, else `osascript` on macOS; a Windows toast through `powershell.exe` on WSL; `notify-send` on Linux. When none of them works, the terminal's.
- **Terminal only (OSC 9)** (`"terminal"`): always the terminal's own, for a terminal that shows them where taskman can't tell, as from inside tmux.
- **Off** (`"off"`): none; the bell still rings.

Setting it up:

- **macOS:** `osascript`'s notifications come from Script Editor, so clicking one opens it; if none show, allow Script Editor's in System Settings → Notifications. `brew install terminal-notifier` shows them as its own, and taskman uses it when it's there.
- **Linux:** `notify-send` (`libnotify-bin` on Debian and Ubuntu) and a desktop that shows notifications, which GNOME, KDE and most others do.
- **WSL:** nothing to install. The toast comes from Windows PowerShell, which Windows lists under Settings → System → Notifications; with Do not disturb on, it goes to the notification centre without showing.
- **tmux:** `set -g focus-events on` in `~/.tmux.conf`, so taskman knows when you've left. For the terminal's own notifications from inside tmux (over SSH, or with Terminal only), also `set -g allow-passthrough on`; taskman passes them through tmux to the terminal outside it.

### Notices

The footer shows what taskman has to say as a toast. A message that says what you just did stays 4 seconds. One that says something didn't go as asked (no PR yet, a key that isn't a command) is in yellow and stays as long; an error (a worktree that couldn't be created, a file that couldn't be written) is in red and stays until your next key, and a later message doesn't replace it. The count of the other sessions waiting on you stays beside it: `▲ 2 need you` for those asking you something, as `ctrl+a w` lists them, and `● 1 finished` for turns that finished, or sessions that ended, since you last looked. A message too long for the row wraps onto the blank row above it, or, on a short window, is cut and ends with `ctrl+a ~ lists it`. `ctrl+a ~` lists them as notices, the last 200 newest first, so one that went by while you were typing in a session can be read again (as tmux's prefix `~` shows its messages). On keyboard layouts where `~` is a dead key, press `~` then Space.

### Usage limits

The footer shows how much of your subscription's usage limits is used, left of the count of sessions waiting: `Claude: 25% · Codex: 14%`, each the percent of the week's limit used, as Claude Code and Codex report it for their own account. It's your account's usage for each CLI, not the selected session's. Where your plan also has a five-hour limit, both are named: `Claude: 5h 40%, week 25%`. Once a limit is at 90% or more, its reset shows beside it: `Claude: 94% (resets in 3h)`. A week that has reached a limit you set says so, with its reset: `Claude: 83% (limit 80%, resets in 2d 4h)` (see [A limit of your own](#a-limit-of-your-own)). A row short of room shows only the selected session's CLI's number, and a shorter one leaves the limits out.

- **It's as fresh as the last response.** The CLIs get the numbers with each response from the model, and taskman merges every reading it reads, window by window: for each window it shows the most used that any session's reading of the current period gave, and a later period replaces an earlier one. A CLI's part of the line is as old as its oldest number, and says so once that's over 15 minutes: `Claude: 25% (2h ago)`. A reading dated more than 5 seconds after now, from a clock that was ahead and has been put right, still counts; its age is taken from the latest reading that was correctly dated when it was read, and after a clock step the line can say `(age unknown)`, or an age too young by the step, until the next correctly dated reading comes. A window drops out of the line when it resets, or once the last reading of it is older than the window itself. A closed ticket's reading still counts, as it was merged when it was read; taskman forgets the merged numbers when it restarts, and starts again from the readings saved by the tickets still there. Use on another machine or in the Claude apps shows once a session here next gets a response.
- **Whole percents, as seen.** Both CLIs have given whole numbers; a fraction shows to a tenth, rounded down, so the line never says 100% before the limit is reached, and less than a tenth shows as `<0.1%`, so `0%` means nothing used.
- **One line per CLI, not per account.** taskman can't tell accounts apart. If sessions use different accounts of one CLI (a `/login` to another account inside a session, or another `CLAUDE_CONFIG_DIR` or `CODEX_HOME` from an earlier run), the account whose window resets later shows, whatever its percent, and the other is hidden. If a provider lowers a percent within a period, the line keeps the higher number until the reset; if it moves a reset earlier, the line can stay at the old number until the new reset time.
- **It needs a subscription.** A session on an API key has no such limits and shows nothing, and nothing shows until a session has had its first response. A login with a spending cap instead can show its spend against it: see [Spend against a cap](#spend-against-a-cap).
- **No reading yet.** When the selected session's CLI has no number on the line and the other CLI has, the line says so (`Claude: 25% · Codex: no reading yet`), so the other's number isn't taken for this session's. That's before a session's first response, and also once a limit has reset, until the next response brings the new number. A Claude session started without taskman's status line (see below) never reports, so with one selected the line says this until another Claude session reports.
- **Your own status line still shows.** Claude Code gives the limits only to a status line command, so taskman starts Claude sessions with one, `taskman statusline`: it saves the limits, then runs the status line from your own `~/.claude/settings.json` (or `settings.json` in `CLAUDE_CONFIG_DIR`, as taskman itself sees it when the session starts) with the same input, and prints what that prints. With none of your own it prints nothing and takes no row.
- **taskman runs only the status line in your own settings file,** never one a project names. Claude sessions start without taskman's, so Claude Code shows the status line it always did and those sessions report no limits, when a project's `.claude/settings.json` or `.claude/settings.local.json` (in the session's folder or the project's main checkout) mentions a status line, or isn't plain JSON in a plain file under 1 MB; when your own settings file isn't plain JSON with a status line of the documented shape; and when your organisation's managed settings set a status line or turn hooks off. If a project's settings start naming a status line while a session runs, that session's status line is blank until its next start (`ctrl+a R`).
- **While a session waits on its subagents,** its reading updates every 30 seconds if you have no status line of your own. With one, taskman adds no timer to it: set `refreshInterval` in your status line if you want that. If you add a status line of your own while a session runs, it runs every 30 seconds in that session until the session's next start.
- **Codex** writes its limits into the session's file under `~/.codex/sessions` (or `$CODEX_HOME/sessions`). taskman reads the end of that file when a tool call or a turn ends, and when it resumes a Codex session, so a resumed session shows its last reading, with its age, before you type; only if it's a plain file in that folder, and it keeps only the numbers.

### Spend against a cap

Some logins report no usage limits: an Enterprise seat with a monthly spending cap, say. Claude Code shows that spend on its own `/usage` screen and passes nothing of it on, so the footer's usage line has no number for Claude. For those, taskman can show an estimate of its own. Set **Claude limit** in Settings → General (`ctrl+a ,`), which on such a login is an amount in dollars a month (see [A limit of your own](#a-limit-of-your-own)), and the footer shows what your Claude sessions cost this month as a share of that cap, marked with `~` as an estimate, in whole percents: `Claude: ~43%`, and from 90% with the reset beside it, `Claude: ~94% (resets in 3d)`. The cap is also your limit: at 100% Claude sessions stop after their turn (see [A limit of your own](#a-limit-of-your-own)), the line says so, `Claude: ~104% (limit, resets in 3d)`, and it goes on counting past 100%. With no cap set nothing shows, and nothing stops.

- **Only for a login known to have no limits.** The estimate shows once one of your listed Claude sessions has had a response that brought a cost and no usage limits: a cap alone shows nothing. So when taskman starts with only new tickets, the estimate waits for the first response.

- **It's an estimate, and taskman's own count.** Claude Code tells each session's status line what the session has cost so far, its subagents included: Claude Code's own figure, at list prices. taskman adds up what each session's cost grows by. What your organisation is billed can differ, and `/usage` is the account's real number.
- **It counts only the Claude sessions taskman ran on this machine,** from the first one started by a taskman that has this. Not counted: the Claude apps, other machines, `claude` run outside taskman, Codex (it reports tokens, not a cost), and a Claude session that starts without taskman's status line (a project that names one of its own, or managed settings; see [Usage limits](#usage-limits)).
- **One cap for every Claude session.** taskman can't tell accounts apart: a session logged in to another account (a `/login` inside it, or another `CLAUDE_CONFIG_DIR`) counts against the same cap.
- **Correct it from `/usage`.** **Spent so far**, under the limit once one is set, shows taskman's count for the period. Set it to what `/usage` says and taskman counts on from that; do it whenever the two have drifted. Emptied, taskman goes back to its own count. Amounts are digits, with up to two after a point and no separator for thousands: `2800` or `2800.50`, not `2.800,00` or `2,800.00`, which mean different amounts in different countries.
- **The reset day.** **Resets on day**, beside it, is the day of the month the cap starts again: the first unless you change it, at this machine's midnight, and in a month without that day, on its last. An account that resets in another time zone is off by those hours on that one night. Changing the day drops a correction, which is of the period it was made in.
- **A login that reports limits shows those,** cap or no cap: once taskman has a reading of Claude's limits, from a response in this run or saved by a ticket's session, it shows them, and between a limit's reset and the next response it shows nothing for Claude, as before. A cap set there isn't in use; Settings shows it as **Monthly cap**, to keep or remove. There the cost counts what the plan covers too, so it says nothing about what's left of any extra credit.
- **Each dollar counts once.** When a session resumes its conversation Claude Code gives it back the cost it had, after `/clear` the cost starts from zero, and a fork begins at its source's cost. taskman counts each start of a session from where its cost began, so none of that is counted twice, in whatever order the numbers arrive. A closed ticket's cost stays counted.
- **What taskman keeps.** A local record of what each Claude session reported it cost, whether or not a cap is set: numbers only (amounts, and the quarter hour each was seen in), in a `.spend` file beside each session's status file and in `spend.json` in the state folder (`~/.local/state/taskman`), saved when it changes (at most once a minute), when a ticket closes and when taskman quits, going back about two months. Nothing is sent anywhere, and `taskman uninstall --purge` removes it with the rest of taskman's data.
- **It goes by this machine's clock.** A cost is counted in the month the clock says when it's seen: a clock that's wrong at a month's end puts that spend in the wrong month, and a correction made while the clock is ahead counts no spend until the clock is past the time it was made.
- **If your login stops reporting limits** (a plan changed to one with a spending cap), the estimate stays hidden, and the limit's row in Settings stays a percent, while a ticket's session keeps its last reading of the old limits. To clear it, quit taskman and remove the `.limits` files under `~/.local/state/taskman/status/`; a session with limits writes its own again at its next response.
- **A record set aside.** If a session's record of what it cost isn't one taskman can read (something else wrote the file), its status line sets it aside as `<KEY>.spend-unreadable` rather than write over it, and taskman says so when it next starts: what it held isn't counted. Correct the amount from `/usage`, and remove the file once you've looked.
- In the config file: `"claude_cap_usd": 500` and `"claude_cap_day": 15`.

### A limit of your own

**Claude limit** and **Codex limit** in Settings → General (`ctrl+a ,`) set a limit of your own on each CLI's usage, for a machine you leave working: at the limit, that CLI's sessions stop after their turn and none starts until you ask (see [At the limit](#at-the-limit)). No limit, unless you set one. There's a row for each CLI you have sessions in (a ticket or agent that runs in it, a reading of its limits, or a limit already set for it), so with only Claude sessions you see only Claude's. The row is the same whatever your login; what it counts in follows what the login reports, so you're never asked which plan you're on.

- **A login that reports usage limits** (a subscription): a percent of the week's limit, from 50% to 95%. Under it is where the week stands now, as the footer has it (`now 41%; sessions stop at the limit`), or `no reading yet` before a session's first response and from a week's reset to the next response.
- **A Claude login that reports none** (an organisation's seat with a monthly spending cap, say): an amount in dollars a month, typed in, such as `2800` or `2800.50`; empty for no limit. It's the cap in [Spend against a cap](#spend-against-a-cap), and once it's set, **Resets on day** and **Spent so far** show under it. The row takes dollars once one of your listed Claude sessions has had a response that brought a cost and no limits; until then, as on a fresh install or with only new tickets, it's the percent row. A login that reports limits never gets a row that takes dollars.
- **Codex's limit is always a percent:** Codex reports no cost. On an API key it reports no limits either: the row says `no reading yet`, and a limit set there never stops anything.
- **The other unit's limit is kept, and isn't in use.** A percent set earlier stays in the config file while the row takes dollars. A cap in dollars stays while the row is a percent, and shows under it as **Monthly cap**: keep it, or choose `remove` and save.
- **The row keeps its form while Settings is open.** What your login reports is looked at when Settings opens; news that comes while it's open shows the next time you open it.
- In the config file: `"claude_limit_percent": 80` and `"codex_limit_percent": 80`, a whole number from 1 to 100. Anything else there is read as no limit, and taskman says so when it starts.

### At the limit

A CLI is at its limit when the week's percent, as the footer shows it, reaches the percent you set, or when the month's spend reaches the whole cap. taskman says so once, naming the limit (`Claude limit reached (80% of the week): sessions stop after their turn · Enter in one to carry on`), and the footer marks the number: `Claude: 83% (limit 80%, resets in 2d 4h)`, or `Claude: ~104% (limit, resets in 3d)`. From then, until usage is under the limit again:

- **Every session of that CLI stops once its turn has ended:** tickets, project agents and the one in front of you. It stops as a sleeping session does (see [Sleeping sessions](#sleeping-sessions)): `☾` in the sidebar, its conversation kept, and `taskman status` lists it as asleep. A turn that's running finishes first, however long it takes. A session with a question for you (a permission, a choice) waits for your answer, and one with a background task running, such as a dev server, is left until that ends.
- **None starts by itself.** A stopped session's pane says why instead of starting when you select it, and a new ticket's or agent's session waits the same way. `taskman wake` is refused, and tells the agent that asked why.
- **What stopped it is named.** The notice, the stopped session's pane and `taskman wake`'s answer each say which limit it was: `80% of the week`, or `$500 a month` for a cap. So a limit you set long ago and forgot shows for what it is, and Settings → General is where to change or remove it.
- **You carry on by asking.** Enter in a stopped session's pane starts it, as `ctrl+a R` does. A session you type into while the CLI is at its limit stays up after its turns. Both last until usage is under the limit again; typing before the limit was reached keeps nothing up, so a machine you walked away from stops whichever session was in front.
- **It isn't a hard cap.** Usage ends past the limit: by the turns that were running when it was reached, which can be long, and by what you start yourself. The CLIs report usage with each response, so the limit is noticed at the first response after it's crossed. Set it with room to spare.
- **Each CLI's limit is its own.** Claude at its limit leaves Codex sessions running, and Codex at its limit leaves Claude's.
- **Nothing stops without a reading.** Before a CLI's first response, and from a week's reset to the next response, there's no number to go by. Codex on an API key reports no limits, so nothing of Codex's ever stops there, and a Claude session started without taskman's status line (see [Usage limits](#usage-limits)) reports nothing either.
- **Under the limit again** (the week or the month reset, or you raised or removed the limit), taskman says so, and nothing starts by itself beyond what always does: the session in front of you, and each other one when you select it or, for a ticket, when an agent wakes it. An agent's stopped session starts when you select it: `taskman wake` takes tickets only.
- **A cap set in an earlier version** only showed the spend. It's now the limit too: Claude sessions stop at 100% of it. Raise it, or empty it for no limit, if that isn't what you want.

### Finding by typing

`ctrl+a /` puts a text box at the top of the sidebar, and the sidebar narrows to the cards that match what you type: a ticket's key (a bare number finds its key, so `52` finds ENG-52), a title (a ticket's own or the tracker's), an agent's name, or a project's name, which shows all that project's cards, folded or not. It's a case-insensitive substring match, not a fuzzy one, over the tickets and agents taskman holds, not the tracker's other issues. ↑/↓ move the highlight, Enter selects the highlighted card as a click would, and Esc closes the box leaving the selection as it was. Either way the full sidebar comes back; this is a one-off find, not a filter that stays on. While the box is in the sidebar, the footer lists these keys, unless a message is showing there. With no match the sidebar says so and Enter does nothing. Nothing typed in the box reaches the session. When the sidebar is folded (with `ctrl+a b`, or by a narrow window), the box opens over the screen instead: what you type on top, and under it the cards that match, a row each with its project, title and state, and the same keys listed under them.

### Another prefix

ctrl+a is also GNU screen's prefix, often tmux's, and start of line in Claude's prompt. Pick another under **Prefix key** in Settings (`ctrl+a ,`, then General), or set `"prefix"` in the config file; every hint follows it, and `a` after the prefix always sends the prefix itself. The choices, and what else uses them:

| Prefix | Also used by |
|---|---|
| `ctrl+a` (default) | GNU screen's prefix, often tmux's; start of line in Claude's prompt |
| `ctrl+b` | tmux's prefix; Claude runs a command in the background with it |
| `ctrl+]` | telnet's escape key; Claude reopens its latest artifact with it, where artifacts are on |
| `ctrl+g` | Claude opens the prompt in `$EDITOR` with it |
| `ctrl+space` | switches input source on macOS; some terminals don't send it |
| `ctrl+\` | free in Claude; a plain shell's quit key |

### Panels

The tracker panel shows for tickets in a project with a tracker, and the GitHub panel when the repository has a GitHub remote and `gh` is installed and logged in. One of them takes the column's full height; with neither, the session gets the width. On a narrow window the panels narrow, then the sidebar folds, then the panels hide, so the session keeps 60 columns (at 80 columns: a folded sidebar and the session). After you install `gh` or log in, `ctrl+a r` brings the GitHub panel up. If `gh` doesn't answer within 30 seconds (a locked keyring, a stalled proxy), Settings says so rather than that it's logged out: check `gh auth status`, then press `ctrl+a r`. A project gh answered for before keeps that answer meanwhile, and its GitHub panel with it. When the tracker can't be reached, its panel says why: no network, a name that doesn't resolve (DNS or a VPN), no connection (a VPN, proxy or firewall), no answer within 20 seconds, or a failure on the tracker's side; it keeps what it last fetched, and taskman tries again on the next refresh. `ctrl+a c` hides the tracker panel's comments, and the setting is kept; while they're hidden, a line says how many there are where they'd be (`── 27 comments hidden · ctrl+a c shows them ──`).

### Sidebar

The sidebar lists each project's agents and tickets, each with its session's state beside its name; a folded project's header shows `●` when one of its tickets needs you or finished a turn, or ended, since you looked, and otherwise the working spinner while one of its sessions is working. A list longer than the screen scrolls: selecting a card out of view, by key or click, scrolls just enough to show it, and the mouse wheel over the sidebar scrolls the list without moving the selection; selecting the selected card again (from `ctrl+a /`, or a click on what shows of it) brings it back into view. The top and bottom rows then say what's hidden past them (`↑ 3 more`, `↓ 5 more`), with `●` when a hidden ticket needs you or finished a turn, or ended, since you looked, and otherwise the spinner while a hidden session is working.

A ticket's card shows its key, then its title, then its PR (or its branch, without GitHub). The title is the tracker's, cut to fit. To tell tickets apart your own way, or when the tracker has none to give, `ctrl+a e` sets a title of your own in its place: it stays in taskman, the tracker's doesn't change, and this one doesn't follow it. Save it empty to go back to the tracker's. A session can set it too, with [`taskman title`](#setting-a-tickets-title-from-a-shell-or-a-session-taskman-title). The key stays on the card's first row, and a folded sidebar shows only the key.

`⚠ no tracker title · ^a e` on a card means taskman has asked the tracker and got no title, or can't ask: a token it can't read, no account picked, or a tracker that refused or didn't answer. `ctrl+a e` opens the title form, which says which, and points to settings when that's where to fix it. It says so for as long as the tracker gives none, also after you've set a title and the card no longer shows the hint. The hint doesn't show once the session has titled its window either, as the card then has that to show; the title form and the tracker panel still say what failed.

What the states mean, as `ctrl+a ?` lists them (a folded sidebar shows the symbol alone):

| State | Means |
|---|---|
| `▲ needs you` | asking you something: a permission prompt, a question or a plan (`▲ 4m` once it has waited a minute) |
| `⠋ working` | working on something |
| `● your turn` | done, and you haven't looked yet |
| `✓ your turn` | done, and seen |
| `■ exited` | ended, and you haven't looked yet |
| `■` | ended, and seen |
| `+ new` | added by `taskman add`, not selected yet |
| `○` | idle, or not started |
| `☾` | asleep: selecting it wakes it (see [Sleeping sessions](#sleeping-sessions)) |
| `✦` before a name | an agent: a session with no ticket |
| `↗ outside` | running in another terminal (see [taskman resume](#continuing-a-session-in-another-terminal-taskman-resume)) |
| `↩ back` | quit in that terminal: Enter resumes it here |

The order is yours to change. An agent moves among its project's agents, a ticket among its project's tickets, and a project among the projects; a card never crosses into another group or project. Press `ctrl+a }` or `ctrl+a {` to move the selected card down or up one place. That starts move mode, where `{` and `}` or ↑ and ↓ go on without the prefix, `p` switches to moving the card's project (every project then shows folded, so each step passes one project, and their folds come back afterwards), Enter or any other key ends it, and Esc puts the order back as it was before the first move. The footer says what is moving and which keys do what. A card stops at the edge of its group.

With the mouse, press on a card and drag it up or down. It becomes a drag only once the pointer leaves the card's rows, so a click selects as before. While you drag, the card stays where it is, dimmed, a line shows where it would land and the footer says where (`move ENG-52 below ENG-61 · Esc cancels`). The line snaps to the nearest place the card can go, wherever the pointer is. A long list scrolls while the pointer rests at its top or bottom edge. Release to drop; Esc cancels. Dragging a project's header moves the project, with every project drawn folded for the drag; a click on the header still folds it, on release. Clicking or dragging a project's header, an empty project's too, makes it the current project, which `ctrl+a n` and `ctrl+a ,` open on, until you select a card.

The order is saved as it is: projects and cards in `tickets.json` keep the order they are listed in, so `ctrl+a [` / `]` follow it, and nothing else in the file changes.

### Sleeping sessions

Each session is a full Claude Code or Codex process, a few hundred MB with its servers, so many open tickets can use up a small machine's memory (WSL gets only part of it by default). A session you haven't selected for an hour is put to sleep: stopped, shown as `☾` in the sidebar, and started again on the same conversation when you select it, as after a restart. Only a session that is idle or waiting for your turn sleeps; never the one in front of you, a project agent, one that is working or needs you, one handed to another terminal (`↗ outside`), or one with a background task running, such as a dev server or a watcher (taskman looks at the processes under the CLI). A task started in the first half minute after the session starts is taken as the CLI's own. A turn you haven't looked at stays marked `● your turn` while the session sleeps. A session that ended isn't put to sleep, but after the same time, once you have seen it end, taskman lets go of its history and keeps only its last screen. A usage limit you set is the one thing that also stops the session in front of you and project agents, once their turn has ended: see [At the limit](#at-the-limit).

**Sleep idle sessions after** in Settings → General sets the time: 15 minutes, 30 minutes, 1 hour (the default), 2 hours, 4 hours or never. **Keep awake at most** optionally limits the sessions running at once, 2 to 20: past it, the idle ones you selected longest ago sleep, whatever the time, except a new session that hasn't had a turn since it started, such as a ticket an agent just added: the limit leaves it for 10 minutes after it starts or was last selected, so the agent's first message reaches it. A sleeping session can't be messaged: while a project agent runs, taskman starts its tickets' sessions so they can be messaged, but not sleeping ones, and `taskman status` lists them as asleep. An agent wakes the one it needs with `taskman wake` (below). `ctrl+a t` and `taskman resume` continue a sleeping session in another terminal.

**`taskman wake KEY`** starts a ticket's sleeping session again in its own pane, as selecting it does, without switching your view; a session that hasn't started since taskman did starts too. It answers once the session's CLI is up (`ENG-52 is awake; message it as ENG-52`), or that it's still starting if that takes more than about 20 seconds. A woken session gets the same 10 minutes' grace under **Keep awake at most** as a new one, so the agent's message reaches it. It needs taskman running, and in a session taskman started it reaches only that project's tickets (`--project NAME` names the project from a shell). Sessions run it without a prompt, like `taskman status` and `taskman add`. It doesn't start a session handed to another terminal, one that ended (you see why in its pane first), a Codex session, which can't be messaged, or any session while its CLI is at a usage limit you set, which it says (see [At the limit](#at-the-limit)).

### Scrolling back

`ctrl+a PgUp` scrolls the session's history back a page (the pane's height less a line, which stays in view), and the keys then go on scrolling without the prefix: PgUp/PgDn a page, ↑/↓ a line, Home to the oldest line the session holds and End back to the bottom. The header shows how far back you are, in place of the folder, and the footer the keys. Esc returns to the live view and goes no further: Claude Code would take it as an interrupt. Any other key returns too and goes on to the session, so you can type at once; letters always type, which is why none of them scroll. Back at the bottom, by key or with the wheel, the keys go to the session again. The mouse wheel over the pane scrolls 3 lines at a time without any of this: what you type goes to the session as usual. A session keeps its place when you switch tickets and back, and when the pane changes size (toggling a panel or the sidebar, resizing the window), but `ctrl+a ctrl+a` and the waiting queue show the session they go to live, where its question is. A restart, or a session woken from sleep, starts at the bottom. Scrolled back in a session that has ended, Enter resumes it. A full-screen CLI (Codex, or Claude's full-screen mode) keeps its history itself, so `ctrl+a PgUp` and `PgDn` reach it as keys, and Codex scrolls its own history with them.

**Scrollback** in Settings → General sets how many rows of history each session keeps, for scrolling back, selecting and `ctrl+a v`: 1,000 to 50,000, 10,000 by default. It's taskman's own memory: a row takes 32 bytes for each column up to its last character, so up to 2.5 KB in an 80-column pane and next to nothing for a blank line. 10,000 rows of a busy session's output in an 80-column pane take about 15 MB, where rows kept at the full width would take 25 MB. A change applies to sessions started after it, sleeping ones included when they wake; a running session keeps its scrollback until it restarts. Scrolled to the oldest row a session still holds, once older ones have dropped off, the pane says where the rest is: both CLIs keep the whole conversation, and `ctrl+o` (Claude Code's transcript mode) or `ctrl+t` (Codex's transcript view) shows it.

### Copying text

Drag over any pane, or double-click a word (a key, path, URL or id) or triple-click a line: a word runs to the next space, quote, bracket or `,` `;` `|` `<` `>`, without a full stop, comma or other sentence punctuation at its end, and clicks must come within 0.4 seconds on the same cell. The text is copied when you let go and stays highlighted until you click, press a key or `Esc`; meanwhile the pane holds still, so the session's output can't move it. To select more than the pane shows, drag past its top or bottom edge, which scrolls it, or use the wheel while dragging; the selection stays on its text as the pane scrolls. `ctrl+a v` opens the session's whole history in `$EDITOR` instead. A full-screen CLI (Codex, or Claude's full-screen mode) keeps its history itself, so only its screen can be selected. `ctrl+c` with text selected copies it again and clears it instead of interrupting the session (the next `ctrl+c` interrupts as usual). Inside tmux the text goes to tmux's buffer, which passes it on to your terminal; otherwise to `pbcopy`, `clip.exe` (WSL), `wl-copy`, `xclip` or `xsel`, and failing those to the terminal as OSC 52. The toast says which. What a session copies itself (Claude Code's `/copy`, say) goes to your terminal as OSC 52, up to about 750 KB of text; only the session you're looking at can set the clipboard, so copy in a session after selecting it; a session can't read your clipboard (taskman doesn't answer); and a warning names a session that tries either, or copies more.

### Light and dark terminals

taskman asks the terminal for its text and background colours when it starts (OSC 10 and 11, as Neovim does), and draws the selected card, the footer, focused fields, hints, yellow and cyan text to suit the background: on a light one the selection is a light grey, hints a grey that reads on it, toasts a dark amber instead of yellow, and the selected card's name, focused labels and titles a dark teal instead of cyan (navy on a darker grey, or when the terminal doesn't say its background). A terminal that doesn't answer within half a second is read from `COLORFGBG` (set by rxvt and Konsole), else taken as dark. Sessions that ask for the colours, as Claude Code and Codex do to pick their own theme, are told the terminal's, so they draw for a light background too. To say which instead, set **Theme** in Settings → General to Light or Dark (Follow the terminal is the default), or `"theme": "light"` in the config file; the setting's hint says what the terminal said. A change applies at once to taskman's own drawing; sessions are told the new colours when they next ask, which Claude Code does when it starts.

### Without colour

Set `NO_COLOR` to any value but an empty one ([no-color.org](https://no-color.org)) and taskman draws without colour, the sessions' output included. Bold, underline and reverse video still show, and what a background colour marked out (the selected ticket, the footer, a focused field, a toast) shows in reverse video instead, so selections stay visible.

### Links

Claude and Codex often show a link's text with the URL hidden behind it. taskman passes those links on to your terminal, so ctrl+click (cmd+click on macOS) opens them as anywhere else. While taskman has the mouse, some terminals want Shift as well: in WezTerm it's ctrl+shift+click. Over SSH they open on your own machine. Inside tmux, links need tmux 3.4 or later with its hyperlinks feature on (`set -as terminal-features ',*:hyperlinks'`).

The tracker and GitHub panels are linked the same way: the ticket's title opens the issue (Jira, Linear and GitHub Issues; a Local files ticket opens in `$EDITOR` with `o`), or its key on the border while the issue loads or can't be fetched, the PR's title opens the PR, each check opens its run, a reviewer's name opens their review, a thread's file and line open the thread, and http(s) URLs in descriptions, comments and reviews open themselves. On an agent's project board, a ticket's key opens its issue and a failing or running check its run.

`ctrl+a l` lists the selected ticket's links first (the issue, the PR, failing then running checks, reviews, threads, URLs in their text, passing checks), then the session's links and the plain URLs in its text, newest first, including ones scrolled away: Enter opens one in your browser (`$BROWSER`, else `wslview`, `explorer.exe` on WSL, `xdg-open` or `open`), `c` copies it. Use it in terminals without links, such as macOS Terminal. Only http(s) links are passed on or opened; others (`file:` paths, editor links) are listed, dimmed, so you can copy them.

### Links on WSL with Windows Terminal

WSL doesn't pass on `WT_SESSION`, so the CLIs don't know links are clickable and print them as plain text. The quickest fix, for Claude only (right here, since Windows Terminal supports links):

```bash
echo 'export FORCE_HYPERLINK=1' >> ~/.bashrc    # or to try it once: FORCE_HYPERLINK=1 taskman
```

For every tool, Codex too, run once in PowerShell: `setx WSLENV "WT_SESSION:WT_PROFILE_ID"`. Windows Terminal can keep running in the background (launch on startup, quake mode), so closing its windows isn't enough: end it in Task Manager, or sign out and in. `echo $WT_SESSION` in a new WSL tab should then print an id.

## Continuing a session in another terminal: `taskman resume`

For what the embedded terminal can't do (select a full-screen CLI's history, search with your terminal, a bigger window), hand the session off: `ctrl+a t` asks the CLI to quit, marks the ticket `↗ outside` and copies `taskman resume ENG-52`. Run it in any terminal: it continues the same conversation, started as taskman starts it, in the ticket's folder with its brief, hooks and name (if the pane's CLI is still quitting, it waits a moment for it). So the sidebar still shows its state (`⠋ working ↗`, `▲ needs you ↗`) and agents can still message it. Inside tmux, taskman offers to open it in a new window.

When you quit it there (`/exit`, `ctrl+d`, or closing the terminal), the ticket shows `↩ back`; press Enter on it to continue in taskman, with the turns from outside. Nothing comes back by itself. Only one copy runs at a time: `taskman resume` refuses while taskman runs the session, and taskman won't start one that runs elsewhere. If taskman can't take the lock that keeps it to one copy (its state folder isn't writable, say), the session doesn't start and the pane says why; fix it and press Enter. A session outside keeps running when taskman quits, and shows as outside again when it starts. It works for agents too (`taskman resume lead`), and for Codex as for Claude. `--project NAME` picks the project when the key is open in several, and `--agent` or `--ticket` picks one when an agent's name is also a ticket's key (`tester-1`); the copied command adds them when needed.

## Worktrees

Each ticket's session works in its own git worktree, so parallel sessions never edit the same files or switch each other's branch, and Codex's sandbox lets it write there without asking.

When you add a ticket that has no worktree yet, taskman creates one: it fetches `origin`, then makes the project's branch for the ticket from origin's default branch, so work starts from the latest main. A branch that already exists, locally or on origin, is checked out instead. The session's pane says "Creating a worktree…" for the few seconds it takes, and the session starts inside it. Its startup instructions name the worktree and branch, and ask for the PR from that branch, pushed under that name: the key in the branch is how taskman and the tracker link the PR, so the PR's title needn't have it.

- **Already has one:** a worktree whose branch has the key (`ENG-52-…`, or `change/ENG-52` from a workflow that makes its own) is used as it is; the Add form shows it. Once taskman has created a ticket's worktree, that one stays the ticket's, even if another with its key appears later.
- **Don't want one:** set Worktree to "Don't create" on the Add form; the session runs in the main checkout, as do agents.
- **No remote, or the fetch fails** (or takes over 30 seconds): the branch starts from your local `HEAD`, and a message says so, and why. git runs without a terminal, so it can't ask for anything: an ssh key with a passphrase has to be in ssh-agent (`ssh-add`), and an https remote needs a credential helper (`gh auth setup-git` for GitHub). Without a remote, the Add form's Base says so before you add the ticket (`from HEAD (master): no remote`).
- **The folder already exists** and isn't the ticket's worktree, or git fails: nothing is touched and the session doesn't start; its pane says why. Fix it and press Enter to try again, or press `ctrl+a M` to run the session in the main checkout instead. If taskman quits before the worktree is made, it carries on at the next start.
- **git isn't run in the worktree:** taskman's own git commands (the check before a worktree is removed, the commits of a turn, `taskman status`) find a ticket's worktree in the repository's own records, not through the `.git` file in the worktree's folder. When no record names the folder, as after it was moved by hand, they don't run there, and the message says so: run `git worktree repair` in the folder, or close the ticket and add it again. The same message with "the folder isn't yours" means git itself wouldn't run there, in a repository another user owns; `git config --global --add safe.directory FOLDER` allows it, as it does for git.
- **The worktree is gone** (removed by hand, outside taskman): the session doesn't start, rather than run in another folder. Its card shows it ended, and its pane and a toast say which folder is gone. Press Enter to make the worktree again in the same place, on the ticket's branch, or `ctrl+a x` to close the ticket. A worktree git keeps locked has to be unlocked first; the pane gives the command. A project folder that was moved or deleted stops its sessions the same way: put it back and press Enter, or delete the project in Settings and add it again where it is now. `taskman resume` refuses too, and says the same.

### Stacked tickets

When one ticket builds on another that hasn't merged yet, set **Base** on the Add form to that ticket (or `taskman add 62 --on 61`). The new worktree starts from the base's branch: the local one or origin's, whichever is newer. The new branch is still named by the project's format. Base applies only when taskman creates the worktree. The session is told to open its PR against the base's branch and to say in the PR that it depends on the base.

```
  ENG-62         ● your turn
  Add SSO
  #15 →ENG-61 ✓2              the PR goes into ENG-61's branch
  #15 →ENG-61 merged ✓2       ENG-61 merged but the PR still targets its branch: retarget it
```

The sidebar shows where a PR goes whenever that isn't the default branch, by ticket key when it's another ticket's branch. Merge the base first. With "Automatically delete head branches" on, GitHub moves the upper PR to main as the base merges, and the arrow goes away; the GitHub panel and `taskman status` then say "ENG-61 merged; PR now targets main". After a squash merge the upper PR still carries the base's commits, so rebase it onto main. taskman never rebases or retargets anything itself; tools like Graphite or git-spice can manage longer chains in the worktree.

### Closing a ticket

Closing a ticket (`ctrl+a x`) offers to remove the worktree taskman created for it, but only when nothing would be lost: no uncommitted, untracked or ignored files, and no commits that are neither on origin nor in its merged PR (commits made after the merge count as unpushed). In a repository with no remote, nothing is ever pushed, so a commit counts as safe once it's on the branch the main checkout is on: until you merge the ticket's branch into it, closing keeps the worktree and says how many commits aren't there (`it has 2 commits not on main (no remote)`), and once you have, it removes the worktree and the branch. If the main checkout's HEAD is detached (no branch checked out), a commit counts as safe once it's on any other local branch (`1 commit on no other branch (no remote)`), and the ticket's branch is kept. Ignored files count because git would delete them with the worktree: a `.env`, a local database, `node_modules/`; untracked files count whatever `status.showUntrackedFiles` says, and so do edits to files marked assume-unchanged or skip-worktree, which `git status` doesn't show either. A repository inside the worktree (a submodule that's checked out, or one a session made there and added) keeps it too (`it has 1 nested repository (not checked)`): taskman's own git doesn't enter a nested repository. Caches that tag themselves with a `CACHEDIR.TAG` (Cargo's `target/`, pytest's, mypy's and ruff's caches) don't count, since their tools rebuild them, nor do the files macOS and Windows leave in folders (`.DS_Store`, `Thumbs.db`, `desktop.ini`), nor symlinks, which git deletes without touching what they point to. Press `r` to close and remove it, with its local branch if that's merged; Enter closes and keeps both. When ignored files are all that's in the way, the dialog lists them (`ignored: .env, data.db and 2 more`) and says that removing the worktree deletes them: `d` closes and deletes them with the worktree, Enter closes and keeps the worktree; ignored files that appear after the dialog opened keep it. Otherwise the dialog says what's there and keeps it, and when git can't check the worktree (it isn't a repository any more, say) it says why and keeps it too. A ticket whose session runs in another terminal (`taskman resume`) doesn't close until you quit it there. Removing stops the session, waits for its CLI to end and checks again first, so a commit made while the dialog was open keeps the worktree and the branch. It also claims the ticket's session, so nothing can start in the folder meanwhile; if that claim can't be made (the state folder can't be written, say), the ticket closes but the worktree stays, and the toast says why. Worktrees taskman didn't create, like your workflow's or your own, are never offered for removal, even one you made by hand in the folder taskman would use, on the ticket's branch; one taskman was creating when you quit, and git finished after, still counts as taskman's. The remote branch is left to GitHub. If you close a ticket while git is still creating its worktree, the worktree is removed the same way once git is done (nothing ran in it), unless you closed it with `taskman close --keep-worktree`. From a shell, `taskman close --merged` does this for every merged ticket at once (see [taskman close](#closing-tickets-from-a-shell-or-a-session-taskman-close)). Closing also deletes what the session left in taskman's state folder, the history `ctrl+a v` saved and its status files, whether or not the worktree stays.

## Agents

An **agent** is a session in a project with no ticket: for a conversation, an investigation, or coordinating the project's tickets. In a project without a tracker, agents are all there is: sessions in the project's folder, at full width. Add one with `ctrl+a n`, set Type to Agent and give it a name (`main`, `oss-planner`; about 12 characters fit the sidebar beside the state, longer names are cut with `…`) and, optionally, a role: a standing instruction added to its startup instructions, like "Review PRs against their tickets". Agents sit first in their project's group, run in the project's folder (the repo's main checkout), and, once the project has tickets, show a project board on the right: for each ticket, why it needs you, its branch, failing and running checks by name, the latest review and the latest comment, then the project's agents with their roles. `ctrl+a e` renames an agent: its session restarts on the same conversation under the new name, which taskman claims before saving the rename, so `taskman resume` under it is refused rather than starting a second copy while the old session is still stopping; a name whose session runs in another terminal can't be taken. Closing an agent (`ctrl+a x`) stops its session but keeps its conversation: add an agent with the same name to that project again and it picks up where it left off, role included.

In a project with a tracker, an agent leaves changes to code and files to ticket sessions: its startup instructions tell it to create a ticket for the work, add it with `taskman add`, and brief that ticket's session, so each change gets its own worktree, branch and PR. It makes a change itself only when you ask it to in its own session, or its role says it may, like "You may edit docs directly". It creates the ticket with `taskman add --new`, on any tracker, with the project's account, so it needs no tracker tools of its own; taskman shows you each ticket it asks to create, and creates it when you approve. In a project without a tracker there are no ticket sessions, and an agent does the work itself.

### Forking a session

`ctrl+a f` starts a new agent whose conversation is a copy of the selected session's, a ticket's or an agent's: fork the planner into a `planner-deep-dive` that knows everything the planner knows and sits in the sidebar (and, in Claude Code, can be messaged), while the planner carries on as it was. Give it a name and, optionally, a role. It runs in the same CLI as the session it came from and, like any agent, in the project's main checkout: a ticket's fork doesn't run in the ticket's worktree, and its first message tells it to leave the worktree and branch to the ticket. The copy is made as the fork starts, a moment after you press Enter (taskman first asks the CLI's version and, for Claude Code, whether it can turn off its recorded system prompt), or once you approve a session's request: a session in the middle of a turn is copied up to what it has saved by then. Its first message, which taskman sends, tells it that it's now the new agent, a fork, with its own session name for messages, and not the session it came from; it then asks you what to dig into. That first message is one short turn of the CLI's.

The fork has a conversation of its own from then on: restarting it (`ctrl+a R`) resumes the fork's, never the original's. Forking needs Claude Code 2.0.73 or newer, or Codex 0.81.0 or newer; with an older one, taskman says so and adds nothing, as it does when Claude Code doesn't answer `--help` in time (fork again then). If the original conversation's transcript is gone by the time the fork starts, the fork starts fresh, and taskman says so. A session that hasn't finished its first turn has no conversation to copy yet. A session asks for a fork with `taskman add --agent NAME --fork KEY`, which waits for your approval like any agent (see [taskman add](#adding-tickets-from-a-shell-or-a-session-taskman-add)).

Every session taskman starts is named (`claude --name`): ticket sessions by their key (`ENG-52`), agents as `<project>-<name>`, from the project's name when the agent was added (renaming a project keeps its agents' session names). Keys only have to be unique within a project (two Local files boards can both have `WP-1`), so while another project has the same key, a session starting is named `<project>/<KEY>` (`beta/WP-1`) instead, with a short id from the folder when two project names look alike (`alpha-web-3f2a/WP-1`); the agents' list and `taskman status` say so. Claude Code sessions on one machine can message each other by name (ListAgents and SendMessage), so an agent can ask `ENG-52` to fix its failing check and hear when it's done. Its startup instructions list the project's tickets, worktrees and PRs. While a project's agent runs, taskman starts that project's ticket sessions too, since only running sessions can be reached. Claude Code's own rules apply to these messages: a session in a different permission mode holds them for your approval. Messaging is Claude Code's feature, not taskman's, and isn't limited to a project: any Claude Code session of yours on the machine can list and message any other, in any project. What keeps a session to its own project in taskman (see [taskman status](#sessions-read-their-ticket-taskman-status)) covers what it reads and starts through taskman, not whom it messages; Claude Code's settings (`crossSessionInbound`, and `deny` rules for SendMessage and ListAgents) govern that.

## Sessions read their ticket: `taskman status`

Every session taskman starts can read its ticket and PR with `taskman status`, and its startup instructions tell it to. It fetches them fresh with the project's own tracker account, so a session needs no tracker tools of its own, and they can't point at the wrong workspace:

```
$ taskman status
ENG-52 · Fix login
Linear · In Progress · Ana · Bug
https://linear.app/acme/issue/ENG-52

Description:
  Users get logged out after a password reset. …

Comments (newest first, 3 of 5; --json has all):
- Ana, 2h ago:
    Repro: reset the password, then refresh.

Worktree: ~/acme-ENG-52 · branch eng-52-login
PR: #31 open · Fix login · https://github.com/acme/web/pull/31
  Checks: 1 failing (lint), 4 passed
  Review: changes requested; latest: changes requested by bo, 1h ago
  Review text (newest first):
  - changes requested by bo, 1h ago:
      Handle an expired token too.
  Review threads: 1 unresolved
  - src/auth/session.rs:88:
    bo, 1h ago:
      This drops the refresh token; keep it.
  Latest comment: bo, 1h ago
    Please add a test.
```

In an agent's session, `taskman status` lists every ticket in the project with its status, its session's state (working, needs you, your turn), branch and PR, and the project's agents with their roles, so the agent works from what's happening now rather than from when it started. `taskman status ENG-52` shows any ticket, from any shell; `--json` gives the same data with every comment, review and review thread. Past the newest 100 tracker comments or review threads it says how many older ones it left out. In a project's folder, a key means that project's ticket, even one taskman doesn't have open, unless the key has another project's prefix; `--project NAME` picks the project. A session taskman started reads only its own project's tickets: a key with another prefix than its tracker's is refused, `--project` for any other project is refused, and neither refusal names the other projects or depends on whether they exist. `taskman add`, `move`, `title`, `close` and `resume` keep to the session's project the same way. The refusal says to run the command with `env -u TASKMAN_REPO` in front, which taskman's allow-list doesn't cover, so your permission settings decide: Claude asks you, runs it if your mode or rules allow it (auto mode can run it unasked) or refuses it; in Codex, its sandbox and approval policy decide. That keeps text a session read in a public project from having it read a private project's tracker unless your settings let it. It only reads: commenting and moving tickets stay with the session's own tools. In a project without a tracker it reports what there is instead of failing: the agents and their sessions' states.

From your own shell, `taskman status` with no key goes by the folder you're in: in a ticket's worktree it shows that ticket, in a project's repository that project's tickets, and anywhere else one line per ticket across every project:

```
$ taskman status
acme-web  ~/src/acme-web
  ENG-52  In Progress  needs you    #31 open, 1 failing (lint)  Fix login
  ENG-60  Todo         not started  no PR                       Rate-limit uploads

taskman status KEY shows one ticket in full.
```

Claude sessions run it without asking. In Codex it needs network access, which Codex's sandbox blocks, so Codex asks before running it; answer "don't ask again for commands that start with `taskman status`" once to allow it from then on.

`--all-projects` shows every project from any folder, reading each one's tracker with its account. If taskman itself fails while fetching a project or a ticket, the answer names it (`failed` and `failed_projects` in `--json`) and the command exits 1, as it does when a tracker or GitHub can't be read. So does `taskman status KEY` for a stacked ticket whose base's PR it failed to fetch: the report still prints, its stack line says the base's PR couldn't be read, `--json` lists it under `failed`, and the command exits 1. In a session it's refused; `env -u TASKMAN_REPO taskman status --all-projects` is up to your permission settings, as above. Without the flag, `env -u TASKMAN_REPO taskman status` still shows the session's own ticket or project.

## Agents hear of changes: `taskman events`

`taskman events --follow` prints a line for each change in the project's PRs and sessions as the running taskman sees it, until it's stopped:

```
ENG-210  PR #97 checks passed
ENG-197  PR #96 merged
ENG-209  session needs you
ENG-214  PR #101 changes requested
```

A PR opened, closed or merged, its checks passing or failing (all of them, not each one), an approval, a change request and new comments (a count); a ticket's session that needs you, finishes its turn or ends. Agents have none of their own, so agents following them don't wake each other with every turn. In a project with tickets, an agent's startup instructions tell it to start it once with Claude Code's Monitor tool, which brings it each line as it comes, so a planner hears of a merge, a failure or a review without asking. Without `--follow` it prints the newest 20 with how long ago each was, and exits; `--json` prints an object per line.

It prints the keys of the project's tickets, PR numbers and fixed words only, never a title or the text of a review or comment: its lines go straight into an agent's conversation, so nothing others can write reaches it, not even labelled as data. `taskman status KEY` shows the text.

taskman notes the changes while it runs, in a file per project under `~/.local/state/taskman/events/`, from what it already fetches for its panels and the sessions' hooks: the command reads that file and asks GitHub nothing. The first look at each ticket's PRs and session after taskman starts is where it starts counting from, so a start brings no flood of old news, and nothing that changed while taskman was closed is told. Each change is told once: a PR shown again after another isn't new, a ticket's PR that merges or closes is told so even when another PR that mentions the key is shown in its place, and a PR first seen already merged or closed isn't told, as it may be an old one the lookup only now finds. `--follow` starts at the newest change, so starting it again doesn't repeat what came before; it says when taskman isn't running, stops or starts again (then run `taskman status` for what changed meanwhile). PR events cover the PRs of the project's own repository: a ticket whose PRs are in another repository (a GitHub Issues tracker on another repository) gets session events only. A ticket's session isn't told of its own changes. Like `taskman status`, it keeps to the session's own project, and Claude sessions run it without asking. It ends when stopped (SIGTERM, ctrl+c), when nothing reads its output any more, or when what started it has ended.

## Adding tickets from a shell or a session: `taskman add`

A ticket you or an agent just created can go straight into taskman, with the project's defaults:

```
$ taskman add 61
Added ENG-61 "Rate-limit uploads" to acme-web; creating worktree ~/acme-web-ENG-61
```

- **What it takes:** a number (`61` becomes `ENG-61`), a key or a link; several at once. On GitHub Issues, `#61` and `acme/web#61` too. `--codex` runs the session in Codex, `--worktree` / `--no-worktree` overrides the project's worktree setting, `--on KEY` stacks it on another open ticket (see [Stacked tickets](#stacked-tickets)), and `--agent NAME` adds a project agent instead. `--new "Fix login"` creates the ticket first (see below).
- **Agents adding agents:** `taskman add --agent tester --role "Run the TUI in tmux and check PRs against their tickets' 'Done when'."` adds a helper whose startup instructions carry the role. taskman shows you the agent and its role first, and adds it when you press Enter: sessions run `taskman add` without asking, and an issue or PR comment could talk one into it. For its first 1.5 seconds this dialog, like a new ticket's (below), ignores Enter and Esc, so a key meant for a session can't answer it. Every line of the role has a `│` bar in front, so none can pass for taskman's own text, and a role too long for the screen scrolls with ↑/↓ (the dialog says how many lines are above and below), with the keys always in view. Once you approve, its session starts, so the agent that asked can message it; it does nothing until someone does. `--role` on an agent that's already open replaces its role from its next session start (`ctrl+a R` restarts it), also after you approve it. `--fork KEY` starts the new agent with a copy of another session's conversation, named by a ticket's key or an agent's name in the same project (see [Forking a session](#forking-a-session)); the dialog says so, as the copy carries whatever that session has read. Tickets that exist are added without asking; a session's new ticket waits for you (see below).
- **Creating the ticket:** `taskman add --new "Fix login"` creates it in the project's tracker with the project's account, the one taskman reads it with, then adds it as above. Linear: in the team the ticket prefix names, in the state the team starts issues in. Jira: in the project the prefix names, as a Task (or the project's first standard issue type when it has no Task); a project that requires fields taskman doesn't fill, such as a sprint or a team, is refused with Jira's reasons, so create that ticket in Jira and add its key. GitHub Issues: in the project's repository, through `gh`'s login. Local files: a file in the board's `todo/` (see [Local files](#local-files-tickets-without-an-account)). `--description TEXT` gives the one new ticket a description, in Markdown; `--new` can be repeated, and each key is printed as it's created. A create that fails isn't tried again, and one that timed out or got a broken answer says the ticket may exist anyway: look in the tracker before running it again. If the tickets were created but couldn't be added, it names them, to add with `taskman add KEY`.
- **A session's new ticket waits for you:** run in a session, `--new` creates nothing by itself. taskman shows who asked and the title and description in full, and creates the ticket when you press Enter: its title and description are published under your account, and text the session read, such as an issue on a public repository, could talk it into putting a secret there. The command waits up to a minute for your answer, then prints the new key as above, or says you declined (Esc) and exits 1. If you haven't answered by then, it says so, and the ticket is still created and added when you approve. From your own shell, `--new` creates the ticket at once.
- **Which project:** the session's, else the one whose folder you're in, else the one whose ticket prefix the key has. `--project NAME` picks one by its name, ignoring case, or its name with dashes for spaces; when that could mean several projects it asks for the exact name. A project without a tracker takes `--agent` only.
- **It doesn't take your focus.** The ticket appears in the sidebar marked `+ new` until you select it, and a message says who added it ("✦ planner added ENG-61"). While a project's agent runs, the new ticket's session starts so the agent can message it.
- **It checks the key** with the project's tracker account, so a typo isn't added; if the tracker can't be reached, the key is added unchecked.
- **taskman closed?** The ticket is added when it starts: "taskman isn't running; ENG-61 is added when it starts."
- **Scriptable:** a ticket that's already open does nothing; one line per key, and exit 0 unless a key failed.

Agents' startup instructions mention it, and Claude sessions run it without asking; a new agent, a role and a new ticket still wait for you in taskman. Codex asks, because it writes to taskman's state folder, outside Codex's sandbox.

## Closing tickets from a shell or a session: `taskman close`

After a wave of merges, close them all at once:

```
$ taskman close --merged
Closed ENG-61. Removed ~/acme-web-ENG-61 and branch eng-61-rate-limit
Closed ENG-62. Kept ~/acme-web-ENG-62: it has 2 unpushed commits
ENG-63's PR #88 isn't merged: not closed
```

- **What it takes:** numbers, keys or links (`taskman close 61 62`), or `--merged` for every ticket whose PR has merged; with keys too, only those of them that merged. Each must be the whole argument: a phrase with a key in it (`"Fix ENG-61 now"`), or a link that doesn't name the ticket where Jira or Linear put it (`/browse/ENG-61`, `/issue/ENG-61`, `/issues/ENG-61`, `?selectedIssue=ENG-61`), is refused rather than guessed at, as closing removes worktrees. For a link that names it elsewhere, such as a Jira Service Management queue's, pass the key or the ticket's `/browse/ENG-61` link. On GitHub Issues, an issue's link and `'#61'` too, in quotes: many shells read an unquoted `#61` as the start of a comment, so `taskman close --merged #61` would run as bare `--merged` and close every merged ticket. A GitHub link that's another project's issue is refused, naming that project. `--keep-worktree` closes without removing anything, and `--agent NAME` closes a project agent.
- **Each ticket closes as `ctrl+a x` closes it:** its session stops, then, once its CLI has ended, the worktree taskman created is removed, with its branch once merged, only if nothing would be lost (see [Worktrees](#worktrees)). Otherwise it stays and the line names the folder and says why, like `Kept ~/src/acme-web-ENG-52: it has ignored files: .env`. Nothing is forced. Ignored files are never deleted from here, and the ticket is closed by then, so the dialog can't either: keep what you need from the folder, then remove it yourself with `git worktree remove` and its path, which deletes ignored files too. taskman looks each PR up fresh first, so a merge from a minute ago counts.
- **Which project:** as for `taskman add`; `--merged` run outside any project covers them all.
- **Not closed:** a ticket whose session you continued in another terminal with `taskman resume` ("quit it there first"), and with `--merged` one whose PR can't be looked up.
- **taskman closed?** The tickets close when it starts. If a dialog is open in taskman, they close once it's answered.
- **A session's permission settings decide.** Unlike `taskman add`, it isn't on the sessions' allow-list, so Claude asks you before a session runs it unless your mode or rules allow it, and in Codex its sandbox and approval policy decide. With prompts on, text a session read can't close your tickets unattended. Like every command in a session taskman started, it keeps to the session's project; `env -u TASKMAN_REPO taskman close …` goes wider, as your permission settings decide.

## Setting a ticket's title from a shell or a session: `taskman title`

`taskman title` sets the title `ctrl+a e` sets, so anything that knows a ticket's title can fill in its card when taskman can't get it from the tracker: a plugin of the session's, a script, or the session itself when you ask it to.

```
$ taskman title "Fix the login redirect"
ENG-52's title is now: Fix the login redirect
```

- **What it takes:** in a session, the title alone means its own ticket, and it can't be one word that reads as a ticket's number or key, in case you meant to name one. To use such a word as the title, name the ticket first: `taskman title ENG-52 sha-256`. From a shell, name the ticket first: `taskman title ENG-52 "Fix the login redirect"`, with `--project NAME` if the folder doesn't say which. The ticket is named as `taskman close` names one: its number, key or link as the whole argument, never a key inside a phrase. On GitHub Issues, an issue's link or `'#52'` names it too, in quotes, as many shells read an unquoted `#52` as the start of a comment. `--clear ENG-52` drops the title, so the card shows the tracker's again. Text from a script may start with a dash, so put `--` before it: `taskman title -- "$TITLE"`.
- **A session sets only its own ticket's title,** and an agent, which goes by its name, sets none.
- **taskman gives it no allowance in a session.** It isn't on the sessions' allow-list, so the session's own permission settings decide whether it asks. When Claude Code asks, its prompt shows you the whole command, and you can allow it for good there. Codex's sandbox applies too, as the command writes to taskman's state folder.
- **It's a snapshot, and stays in taskman.** It doesn't follow later changes in the tracker, and nothing is sent there. The last title set wins, whether you set it or a session did. It counts as untrusted: it's cleaned to one line of up to 200 columns, and stays out of sessions' startup instructions, branch names and `taskman status`. Closing the ticket drops it.
- **taskman doesn't run this for you.** It never starts a turn or spends tokens to find a title.
- **taskman closed?** The title is set when it starts.

## Local files: tickets without an account

A project's tracker can be a folder of markdown files in the project, with no account and no network. Each subfolder is a column, and the folder a ticket is in is its status:

```
workplan/
  backlog/
  todo/      WP-4-add-export.md
  doing/     WP-3-fix-login.md
  review/
  done/      WP-1-first-run.md
```

- **Set up:** in the project's settings pick **Tracker: Local files**. **Tickets folder** defaults to `workplan`, and **Ticket prefix** to the one the folder's ticket files use already, else one from the project's name (`AW` for `acme-web`). Saving creates `backlog/ todo/ doing/ review/ done/` if the folder is missing or empty.
- **Files:** a ticket is `<KEY>-<slug>.md`, a regular file: links are ignored, so a repository can't point a ticket at a file elsewhere on your disk. The key comes from the name; the slug is free, and with the default branch format the ticket's branch is the key and the slug in lowercase letters, digits and dashes (`WP-3-fix-login`; `wp-3-Fix_Login.md` gives the same). The first `# ` heading is the title (else the slug), the rest is the description, and optional frontmatter adds type, priority and assignee:

  ```markdown
  ---
  type: bug
  priority: High
  assignee: ana
  ---
  # Fix login

  The login form forgets the workspace.
  ```
- **Columns:** the usual five in their order, then any other folders alphabetically; a number prefix (`01-ideas`) sets the order and isn't shown. `done` shows green, `doing` and `review` yellow, the rest blue.
- **Adding:** `ctrl+a n` takes a number or key for a file already on the board. Any other text is an agent's name while Type is Agent, as the form opens; set Type to Ticket (←/→ on Type) and it's the title of a new ticket, written into `todo/` with the next number (the form says which before you press Enter). The tickets not done (outside `done/`, or the last column on a board without one) are listed under the field, narrowed as you type: to add one of them by its title rather than create a new ticket, highlight it with ↑/↓ and press Enter. An assignee in a ticket's frontmatter is just text, so none is marked as yours. From a shell or an agent: `taskman add 3`, or `taskman add --new "Fix login"`.
- **Moving:** move the file by hand, or run `taskman move WP-3 review`. The column is its name or its folder's, in any case; a name ending in `/` means that folder only, for two columns of the same name (`02-doing` and `doing`: `taskman move WP-3 doing/`). A name that could mean two columns (`TODO` beside `todo` and `Todo`) is refused, listing them as you can type them, rather than taking the first. The panel follows within a moment: it rereads the files as they change. `ctrl+a o` opens the ticket's file in `$VISUAL` or `$EDITOR` (vi if neither is set).
- **Worktrees:** if the folder is committed, each worktree has its own copy of it. taskman only ever reads and writes the one in the project folder: the panel, `taskman status`, `taskman move` and `taskman add --new` all use it, wherever they run, and sessions are told a worktree's copy isn't the board. In a repository with no remote, closing a ticket keeps its worktree until its branch is merged into the branch the main checkout is on (see [Closing a ticket](#closing-a-ticket)); a worktree kept before that can be removed with `git worktree remove` and its path.
- **Committing is up to you.** taskman never commits these files. Commit `workplan/` for a board the team shares (moves then show as changes on main), or add it to `.gitignore` for a private one.

Comments aren't separate yet: write them in the file's body.

## GitHub Issues: the repository's own issues

A project whose work is tracked in its GitHub repository's issues can use them as its tracker. There is no account and no token: taskman asks `gh`, as the PR panel does.

- **Set up:** in the project's settings pick **Tracker: GitHub Issues**. The repository is the one `gh` uses in the folder, read from its git remotes when you save (see [Set up](#set-up)), so the project needs a GitHub remote and `gh` logged in; without a remote the form says so and doesn't save. **Ticket prefix** defaults to one from the repository's name (`WEB` for `acme/web`).
- **Keys:** an issue's key is the prefix and its number: issue #12 is `WEB-12`. That key names its session, branch (`WEB-12-fix-login` by default) and worktree folder. The Add form and `taskman add` take `12`, `#12`, `WEB-12`, `acme/web#12` or the issue's link; a pull request's link or number is refused, as is an issue of another repository.
- **Adding:** `n` lists the repository's open issues under the Ticket field, those assigned to you first, and narrows the list as you type a number or words of a title (see [Use](#use)); Enter adds the one issue that matches, or the one highlighted with ↑/↓. A closed issue isn't listed, but its number adds it, and its panel says it's closed.
- **The panel** shows the issue's title, whether it's open or closed (and why: completed, not planned, duplicate), its labels and assignees, its body, the newest 100 comments and the pull requests that close it.
- **The PR panel** shows the pull request GitHub links as closing the issue ("Fixes #12" in its description, or linked in the issue's sidebar) when there is an open or merged one, and otherwise finds it by branch and key as for other trackers.
- **Several GitHub accounts:** `gh` uses its active account for the issue's host. If the panel says `gh` can't see the repository, switch with `gh auth switch`, or give the token access to private repositories with `gh auth refresh -s repo`.

## When a session ends

When a session's CLI exits, its pane keeps its last screen, so whatever it said before it went (an expired login, a bad flag) stays in view, with a bar under it saying how it ended, like `Claude exited with code 1 · Enter to resume · ctrl+a x to close the ticket`. A CLI that didn't start says so instead, and what to do: when it isn't installed or isn't on PATH, install it, or start taskman with `TASKMAN_CLAUDE` (`TASKMAN_CODEX`) set to its path, then press Enter. If taskman itself stopped reading a session after an error, the bar says that and where the details are (`panics.log` in the state folder); the CLI is stopped, and Enter resumes it. An ended pane you have looked at and then left alone for the sleep time (see [Sleeping sessions](#sleeping-sessions)) keeps only its last screen, not its history.

## A session that won't resume

If the pane says a session didn't resume and shows "That session is running in the background", Claude Code is running that conversation as one of its own background sessions (`claude --bg`). Press Enter to run `claude stop` on it and resume it in the pane. If that fails, run the `claude stop <id>` command Claude names yourself, then press Enter.

## Codex sessions

A ticket or agent can run in OpenAI's Codex CLI instead of Claude Code: in the Add form (`ctrl+a n`), set CLI to Codex. Codex sessions get the same status in the sidebar, the same panels and resume after a restart. What they can't do is messaging: agents only message Claude sessions, so no agent can reach a Codex session, and a Codex agent can't message the tickets.

So keep a project's tickets on one CLI, and use the other for one-offs, like a review agent that reads a ticket's worktree or `gh pr diff`. A project can be all Codex; its agents just can't coordinate its tickets. The board marks Codex tickets `codex · can't message`. Set `TASKMAN_CODEX` to run another `codex` command.

## How it works

- **Ticket → branch → PR.** taskman looks for a worktree branch ending in `/<KEY>` (worktrees your workflows create), then any branch containing the key as a whole (`ENG-5` doesn't match `eng-52-login`), then a PR whose title or branch mentions the key. The worktrees it creates use the project's branch format, which always contains the key, so their PRs are found by the branch alone and their titles needn't name the key; push the branch under its own name, as a PR from a renamed branch without the key isn't found.
- **`taskman status`.** Sessions get a `taskman` first on their PATH that runs the binary they were started by (a link in `~/.local/state/taskman/bin`), and Claude's `--settings` allow `Bash(taskman status:*)`. What it prints from the tracker and GitHub is labelled as data and cleaned of terminal escape codes, and briefs carry no tracker text (see [design.md](design.md#untrusted-text)). The ticket is the session's `TASKMAN_TICKET`; outside sessions, the ticket whose worktree it runs in (its session's folder, or the worktree of a branch with its key), else the project whose repository it runs in. `TASKMAN_REPO` says which project the session's ticket is in, since the same key can be open in two. A ticket taskman doesn't have is matched to a project by its prefix (`ENG`), else by the repository it's run in.
- **`taskman add`** never edits `tickets.json`, which the running taskman would overwrite. It leaves a request in `~/.local/state/taskman/inbox/`; taskman adds it within a second, through the same code as the Add form, and writes a reply the command prints. taskman rewrites `inbox/alive` (its version) while it runs, so the command knows not to wait when it's closed (the request then waits for the next start) and refuses options an older running taskman would ignore. Claude's `--settings` also allow `Bash(taskman events:*)`, `Bash(taskman add:*)` and `Bash(taskman move:*)`; an agent, a role or a session's new ticket still waits for you to approve it. `taskman close` goes through the same inbox, but isn't allowed, so the session's permission settings decide: Claude asks you unless your mode or rules allow it.
- **taskman's own files.** Claude's `--settings` also deny sessions' file tools any edit of the state folder and the config folder (or, with `TASKMAN_CONFIG`, the config file and its `tokens` folder), and any read of the tokens, in every permission mode. taskman's commands write those files themselves, so they still work from a session. A command Claude doesn't recognise (`cp`, `mv`, a script, `python3`) isn't covered; see [SECURITY.md](../SECURITY.md#what-a-sessions-file-tools-cant-touch).
- **taskman's own git.** taskman runs git as you, with your configuration: your hooks run when it makes a worktree or fetches (a `post-checkout` that sets a worktree up, husky), and your ssh command, credential helper and filters apply. It names the repository's git folder on each call rather than leaving git to find it from the folder, never looks inside a repository nested in a worktree, and turns off two helpers its own calls don't need (the file monitor and commit signature checks). That narrows what content written into a worktree can make those calls do; it's hardening, not a boundary. A session that isn't sandboxed can run anything you can, including writing the hooks and build scripts that you and your tools run later (see "taskman's own git calls" in [design.md](design.md)).
- **Usage limits.** Each session saves its account's limits beside its status file (`<KEY>.limits`): the percents and the reset times, and for Codex the session's token counts, as numbers only. The footer shows, for each window, the most any reading of its current period gave. See [Usage limits](#usage-limits).
- **What sessions cost.** Each Claude session's status line also notes what Claude Code says the session has cost, in `<KEY>.spend` beside its status file, and taskman keeps the total in `spend.json` in the state folder: numbers only, for the last two months, cap or no cap. The footer shows it only against a cap you set. See [Spend against a cap](#spend-against-a-cap).
- **Status.** taskman starts each `claude` with `--settings` adding hooks that call `taskman hook <state>`, told which session they're for on their command line, which writes `~/.local/state/taskman/status/<project>-<hash>/<KEY>.json` (a folder per project, since keys repeat across projects). Codex gets the same hooks with `-c`, marked trusted for that session only. Your own settings, Claude's and Codex's, are untouched.
- **Refresh.** The ticket on screen refreshes Jira every 30s and GitHub every 20s; the others every 3 min and 1 min. A project's tickets look up their PRs together, in one GitHub query, so one may refresh up to a quarter early to join the others. It also refreshes right away when Claude uses a Jira tool, pushes, or runs `gh pr`/ `gh run` (a hook writes a signal file), when Claude finishes a turn, and when you switch to a ticket whose data is over 30s old. `ctrl+a r` refreshes now. In the background, a PR's checks, reviews, comments and threads are fetched again only when the PR changed (a push, a comment or review, a new state, a conflict with its base appearing or going, or its checks passing or failing overall; a check finishing while others still run shows once you select the ticket); the ticket on screen fetches them on every refresh. Each panel shows how fresh its data is, in minutes; routine refreshes are silent, and a spinner shows only for ones you're waiting on.
- **New comments.** Comments on the issue, and comments and reviews on the PR, that arrived since you last selected a ticket are counted on its sidebar card (`3 new comments`). An agent's board says where they are: `2 new Jira comments` (`issue comments` on GitHub Issues, so they aren't taken for the PR's), `1 new PR comment` (reviews count as comments), or `2 new Jira comments, 1 on the PR`; where that doesn't fit, just `3 new comments`. Selecting the ticket marks them all read, whatever panels are showing, and so does a refresh while you're on it. While you stay, the ones that were new keep their `●` in the panels; they lose it when you leave the ticket, or with `ctrl+a m`. Once read, a comment stays read, whatever a refresh loads.
- **What no hook reports.** Approving a permission prompt fires no hook in either CLI, so the key that answers it (Enter, a digit or Esc in Claude; Enter, `y`, `n` or Esc in Codex) shows the session working at once; if Claude stays still after it, the prompt is still waiting and it shows "needs you" again. Answering a question or a plan doesn't: it waits until all are answered. Claude Code fires no hook when you stop it with Esc or ctrl+c either, so taskman watches for its "Interrupted" line, or 2 seconds of stillness, after those keys, and treats a "working" session that has drawn nothing for 8 seconds as stopped (a working CLI redraws constantly). Neither CLI fires a hook while it asks whether to trust a folder it hasn't been told to trust, so taskman reads the screen for that question until the session's first hook, and shows the session as needing you while it waits. Codex reports interrupts with a hook. With Codex's automatic reviewer on ("Approve for me" in `/permissions`), Codex reports each approval request before its reviewer decides it, so taskman reads the screen first: while Codex says "Reviewing approval request" the session shows working, with no bell or notification, and only a prompt Codex puts to you shows "needs you", up to a second after Codex reported it.
- **Resume.** The hooks also record the session id, so after a restart a ticket resumes its last conversation when you select it (`claude --resume`, `codex resume`). Two sessions never share one: if Claude Code switches an agent onto another session's conversation (a rare bug with agents in one folder), taskman keeps the agent's own and tells you to restart it.
- **Starting.** `taskman` with no command starts the TUI; anything else it doesn't know (`taskman stauts`) is refused with exit code 2, and `taskman help` is `taskman --help`. It needs a terminal: over SSH, `ssh -t host taskman`, as without `-t` there's none.
- **Quitting.** SIGTERM, SIGHUP and SIGINT quit like `ctrl+a q`: the terminal is restored, the sessions stopped, and a worktree still being removed or created gets up to 30 seconds to finish; a second signal ends taskman at once. Commands taskman runs for itself that are still going (gh, git, a token command) are stopped with it, except git creating or removing a worktree, which is left to finish. They're asked to stop first, so git cleans up after itself: no `index.lock` is left behind to fail your next commit. Closing the terminal (or losing the SSH connection) quits taskman too: its sessions stop within 6 seconds, and taskman itself once a worktree still being removed or created has finished (up to 30 seconds). `ctrl+a q` first waits for worktrees still being removed, and for git to finish creating the worktree of a ticket you closed meanwhile (unless closed with `--keep-worktree`), and says so; if taskman stops some other way meanwhile, git finishes the removal and the ticket can't be added back into that folder until it's done. A crash in one session's output ends that session only; the error goes to `~/.local/state/taskman/panics.log`. A crash in background work (fetching a ticket or its PR, creating a worktree, testing a connection) shows as that work's error, with a red message pointing to the same file, and `ctrl+a r` (Enter, for a worktree) tries again.
- State (projects, tickets) lives in `~/.local/state/taskman/tickets.json` (`$XDG_STATE_HOME/taskman` if that's set to a full path; an empty or relative one is ignored, as the XDG spec says, and `$XDG_CONFIG_HOME` the same way). Saves write a file beside it and rename it over the old one, keeping its permissions; when tickets.json or config.json is a link (stow, home-manager), the file it leads to is written and the link stays. If it or the accounts file can't be read (a typo, a file that isn't text, or one written by a newer taskman in a format this one doesn't read), taskman says so and doesn't start, leaving the file as it is: fix it, or move it aside to start without it. Settings a newer taskman added and this one doesn't know are kept when it saves. Only one taskman runs per state folder: a second one is refused, since each would overwrite the other's saves, and says which process holds it, also when the `lock` file in the state folder was removed meanwhile, or when the state folder is shared with another machine (a network folder) whose taskman is running: then it names that machine too. One killed (`kill -9`, out of memory) or crashed holds nothing, so taskman starts again at once, saying the last one didn't quit cleanly.

## When Claude Code or Codex changes

Each session is the real CLI, so a new Claude Code or Codex version works in taskman as it does in a terminal. What taskman adds depends on a few things the CLIs provide:

- **Hooks**, passed to Claude with `--settings` and to Codex with `-c` (with the hook trust Codex expects), which tell taskman when a session is working, waiting on you or done, and which conversation to resume.
- **The session's output**, for what fires no hook: Claude's "Interrupted" line after Esc or ctrl+c, and a working session that's gone quiet for 8 seconds.
- **Claude's permission rules for paths** (`Edit(//path/**)`), which keep sessions' file tools off taskman's files: if Claude changes how a path in a rule reads, they could stop matching without a word.
- **The command-line options** taskman starts sessions with (`--settings`, `--name`, `--resume`; `-c` and `codex resume`): one a CLI drops or renames needs a taskman update.
- **Claude Code's own session messaging,** for agents.
- **Where each CLI reports its usage limits:** the `rate_limits` Claude Code gives a status line command, and the last `token_count` line of the rollout file Codex's hooks name, or that taskman finds by the conversation's id as it resumes it (seen with Claude Code 2.1.332 and Codex 0.171 and 0.172). If either renames or reshapes those fields, the footer shows no limits; if one changed what a field means (a percent left instead of used, say), the footer would show the wrong number until taskman is updated.
- **What Claude Code says a session cost:** `cost.total_cost_usd` and `session_id` in a status line command's input, and how the cost behaves: restored when a conversation resumes, zero after `/clear`, a fork starting at its source's (seen with Claude Code 2.1.333). If the field goes or is renamed, the estimate against a cap stops growing; if a cost started going down inside one running session, that session would be counted too high or too low by up to what it held.

These were last checked with Claude Code 2.1.296 and Codex 0.162 on Linux; [design.md](design.md#status-comes-from-hooks-passed-with---settings) has the details and the [roadmap's known gaps](roadmap.md#known-gaps) what hasn't been checked. If a CLI changes its hooks, its output or its messaging:

- **Keeps working:** the session itself, with every command, prompt and plugin, and the ticket and PR panels on their regular refresh.
- **Degrades:** the state in the sidebar ("needs you", "your turn", working) can lag or be wrong, an interrupt may show only once the session has gone quiet, panels no longer refresh the moment a session pushes, a restart may start a new conversation instead of resuming, and agents may not reach other sessions.

If you see that after a CLI update, [open an issue](https://github.com/sanagnos/taskman/issues/new/choose) with `taskman --version` and `claude --version` or `codex --version`.
