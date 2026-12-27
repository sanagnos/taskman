# taskman

**One window for all your parallel Claude and Codex work: every ticket's session, issue and PR in one place.**

https://github.com/user-attachments/assets/7b06da08-d547-4471-bf84-406626724668

taskman is a terminal UI for working on several tickets at once. Each ticket gets the real `claude` CLI (or `codex`) working in its own git worktree, with its Jira, Linear, GitHub or Local files issue and its GitHub PR beside it. The sidebar tells you which session needs you, and project agents coordinate the tickets by messaging their sessions.

## Install

On macOS or Linux, including Windows with WSL:

```bash
curl -fsSL https://raw.githubusercontent.com/sanagnos/taskman/main/scripts/install.sh | bash
```

It installs into `~/.local/bin`, checking every download against the release's checksums and, with `gh` logged in, its signed attestation. With `gh` logged in, taskman keeps itself up to date; without it, it tells you when to run `taskman update`. [Updates](docs/guide.md#updates) has the details and how to turn it off. Or build it with Rust 1.88 or newer:

```bash
cargo install --locked --git https://github.com/sanagnos/taskman
```

Prebuilt binaries cover macOS and Linux on x86_64 and arm64, WSL included ([Platforms](docs/guide.md#platforms)); elsewhere, build from source. The [guide](docs/guide.md#install) has other ways to install, and `taskman uninstall` removes it. On a Linux server you ssh into, `taskman service install` keeps it running in the background, from boot, in tmux (3.2 or newer), and `taskman attach` attaches to it; on a Mac, it runs so while you're logged in ([guide](docs/guide.md#on-a-server-in-the-background-taskman-service)).

## Requirements

- **Claude Code**, installed and logged in (`claude` on your PATH), and **git**.
- Optional: the **GitHub CLI** (`gh`, logged in) for the PR panel, and **Codex** (`codex`) to run some sessions in Codex instead.
- Optional: your tracker's **GitHub integration**, to move tickets on their own as their PRs open and merge, and its **Claude Code plugin** (an MCP server in Codex) for sessions to comment on or move tickets themselves. taskman reads tickets without either.
- Optional: **tmux** 3.2 or newer, with **systemd** on Linux, to run taskman in the background with `taskman service`.
- A wide terminal: about 150 columns gives the session room beside the panels. It works down to 80x24, where the sidebar folds and the panels hide. On Windows, use Windows Terminal with WSL.

## Quick start

1. Run `taskman` and press Enter to start Claude in your home folder. Or press `ctrl+a P` and enter the path of a folder you work in, then give its first agent a name, or just press Enter to call it `main`: an agent is a named helper with a session in that folder.
2. Every command starts with the prefix, `ctrl+a`, which shows the command keys; other keys go to the session. `ctrl+a ?` explains them. Claude asks once per repository you haven't trusted in Claude Code; answer in the pane.
3. For tickets, pick a tracker in the same form, or later with `ctrl+a ,`: Jira Cloud, Linear, GitHub Issues or Local files. A Jira or Linear token goes in your keychain, or a file only you can read where there's none, never in the config ([Storing a token](docs/guide.md#storing-a-token)). Then `ctrl+a n` adds a ticket by number, key or link.
4. `ctrl+a [` / `]` switch tickets, `ctrl+a /` finds one by name or key, and `ctrl+a ctrl+a` jumps to the next one waiting on you.
5. `ctrl+a q`, then Enter, quits; sessions resume where they left off next time.

Use tmux or screen with `ctrl+a`? Pick another prefix in Settings. The [guide](docs/guide.md) covers the rest.

## Why

AI lets you work on many tickets at once, but each ticket is really three windows: the **session** doing the work, the **issue** where the comments land, and the **pull request** with its checks and reviews. With *N* projects of *M* tickets, that's *N × M × 3* windows, and juggling them is what slows you down.

taskman organises the work the way you think about it, **project → ticket**, and shows each ticket's three side by side:

```text
+- Tickets -----------+-------------------------+- Jira: ENG-52 -----------+
| v checkout-service  |                         | Bulk import: validate    |
| > ENG-52 NEEDS YOU  |  Claude Code, the real  | In Progress              |
|   PR #412: 1 fails  |  CLI, working in this   | -- 3 comments, 1 new --  |
|   ENG-53 working    |  ticket's worktree      | * Ana, 2m: can we also   |
|   PR #415 approved  |                         +- GitHub: PR #412 --------+
| v billing-api       |                         | 8 passed, 1 failing      |
|   * orchestrator    |                         | x e2e-tests, 2m ago      |
|   ENG-7 your turn   |                         | changes requested        |
+---------------------+-------------------------+--------------------------+
```

- **One place per ticket.** Its session, its issue and its PR together, and the next ticket one keystroke away.
- **You see where you're needed.** The sidebar says which session is waiting on you, so you don't check each one.
- **Grounded in the sources of truth.** The issue comes from your tracker and the checks and reviews from GitHub, refreshed as they change and at once when a session comments or pushes.
- **Agents carry the coordination.** A planner can split the work into tickets, start a session for each and follow up with them, so you direct the work instead of relaying it.

## How

![taskman: three projects on Jira, Linear and Local files, a stacked ticket, a session waiting on you, and a project agent messaging a ticket](https://github.com/sanagnos/taskman/raw/main/docs/taskman.gif)

- **Ticket:** an issue with its own session, git worktree and PR; the session reads them with `taskman status`, so it needs no tracker tools.
- **Session:** the real `claude` (or `codex`) CLI, not a wrapper, so every command, skill and plugin works, new features and models as soon as you update the CLI, and it resumes after a restart.
- **Prefix:** every key goes to the session except after `ctrl+a`; `ctrl+a ?` lists what follows it.
- **Where you're needed:** `▲ needs you` when a session asks for permission or a decision, `● your turn` when it finished while you were elsewhere; `ctrl+a ctrl+a` jumps to the next one.
- **Links:** ctrl+click (cmd+click on macOS) opens a session's links, the issue, the PR, a check or a review; `ctrl+a l` lists them.
- **Agents:** named helpers with no ticket, each with its own session, for planning, reviewing or coordinating; a role gives one a standing job.
- **Messaging:** sessions are named after their ticket (`ENG-52`) or agent, so any Claude session can message any other: "ENG-52, your e2e check fails; can you fix it?" Between Codex and Claude, and from one Codex session to another, `taskman send` carries the message, within a project and for sessions that aren't sandboxed.
- **Fan out:** a planner adds tickets with `taskman add`, each with its own session it can direct, and hears of their merges, failing checks and reviews with `taskman events --wait`; agents it adds wait for your OK.

None of the integrations are needed to start. A project is just a folder, and taskman shows only what each project has connected:

| The project has | You get |
|---|---|
| a folder | agents, whose sessions run in that folder |
| + a tracker (Jira, Linear, GitHub Issues or Local files) | tickets, each with its own session and the issue beside it; in a git repository, each in its own worktree |
| + a GitHub remote, with `gh` logged in | the PR panel on its tickets |

Pointing taskman at a public repository's issues? Text from trackers and PRs is treated as untrusted; [SECURITY.md](SECURITY.md#tracker-and-pr-text-is-untrusted) says how.

## How it compares

With one or two sessions and no tracker, tmux or a few terminal tabs running `claude --worktree` (or `codex`) are enough, as are the CLIs' own ways of running several sessions. taskman doesn't change what a session can do: it runs the same CLI. What it adds is around the sessions:

- **The ticket and PR beside each session,** fetched from Jira, Linear, GitHub Issues or Local files, and the PR from GitHub, so a ticket's comments, checks and reviews are on the same screen as the work.
- **"Needs you" across every session and project** in one sidebar, and a key that jumps to the next one waiting.
- **A worktree per ticket,** created from the latest main when the ticket is added, and offered for removal when it closes if nothing in it would be lost.
- **Sessions that resume after a restart,** each on its own conversation, with one copy of a session running at a time.
- **Sessions that message each other,** by ticket key or agent name, so a project agent can split work into tickets and follow up with their sessions (Codex and Claude sessions alike, but for sandboxed ones).

## When Claude Code or Codex changes

taskman runs the Claude Code and Codex you already have installed and adds to them; it doesn't replace them or change your settings: what it needs, such as its hooks, it passes to each session as it starts it. So a session that isn't sandboxed works as it does in a terminal, and new features and models work in sessions started after you update the CLI. If an update changes something taskman relies on, the session itself normally goes on; what can be wrong or stop until taskman is updated is what taskman adds, such as the sidebar's state, resuming, messages between sessions and the usage numbers. If it drops an option taskman starts the CLI with, sessions may not start from taskman until then, but you can continue the conversation by running the CLI directly (except a sandboxed session's).

If you see that, run `taskman update` and restart taskman. If it's still wrong, [open an issue](https://github.com/sanagnos/taskman/issues/new/choose) with `taskman --version` and `claude --version` or `codex --version`, or use **Report a bug** in Settings → Help & feedback, which fills them in. The [guide](docs/guide.md#when-claude-code-or-codex-changes) says what taskman relies on and which versions each part was checked with.

## Learn more

- [Guide](docs/guide.md): setting up, the keys, worktrees, agents, the commands, how it works.
- [Design](docs/design.md): why things are built the way they are.
- [Roadmap](docs/roadmap.md): ideas not built yet, and known gaps.
- [Security](SECURITY.md): what taskman trusts, and how to report a vulnerability.
- [Architecture](docs/architecture.md): a map of the code, for contributors.
- [Contributing](CONTRIBUTING.md) and the [changelog](CHANGELOG.md).
- [Sponsor](https://github.com/sponsors/sanagnos): support taskman's development.

taskman is an independent project, not affiliated with or endorsed by Anthropic or OpenAI.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.

taskman is built from open-source Rust crates under MIT, Apache-2.0 and similar licenses. Their notices are in [LICENSE-THIRD-PARTY](LICENSE-THIRD-PARTY), which every release archive carries beside the binary and `taskman --licenses` prints.

Unless you explicitly state otherwise, any contribution you intentionally submit for inclusion in taskman, as defined in the Apache-2.0 license, is dual licensed as above, without any additional terms or conditions.
