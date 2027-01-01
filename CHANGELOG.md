# Changelog

What changed in each release; a release's notes on GitHub are its section here. What's merged but not released yet is in [changelog.d/](changelog.d/), a file for each change, which the release moves in here. Versions follow Cargo's rule for 0.x: the patch number (0.1.1) for anything compatible, fixes and new features alike, and the minor (0.2.0) for breaking changes, such as changed keys, config or saved-state format, or a removed command.

## 0.1.76 - 2027-01-01

- A Codex session no longer says it needs you, with a bell and a notification, for an approval Codex gives by itself without showing it, such as a subagent's. It needs you only once Codex asks you, however late the question comes; an MCP server's tool, a subagent's request and a narrow window are recognised too.
- A Codex session keeps saying it needs you while Codex's question is open, also when another of its tools or agents finishes something meanwhile.

## 0.1.75 - 2026-12-31

- **Voice on a remote box (experimental):** `taskman voice` lends a box you reach with ssh your computer's microphone and speakers, for `/voice` in Claude Code and Codex there. It works from a Mac, from Linux and from WSL on Windows; on Linux and WSL it uses the sound server that runs there (PulseAudio, PipeWire or WSL's own). It's off by default: turn it on in Settings, General. While it's open, any program running as you on the box can listen, and so can the box's administrators. See "Voice on a server" in the guide.

## 0.1.74 - 2026-12-29

- Enter and Esc answer an approval dialog (a new ticket, an agent, a project, a decision) as soon as it's on screen, so several in a row take one press each. They used to wait until you'd pressed no key for 1.5 seconds. An Enter pressed for something else just as a dialog opens, or held down, can now approve it. The Enter that ends a line you're typing still doesn't.
- Enter in an approval dialog approves a text longer than the screen, instead of scrolling to the part you haven't seen. The dialog says how many lines are hidden, and the arrows, PageUp/PageDown and the wheel show them.
- A session opened from the tiles, or by Enter on the welcome screen, takes keys as soon as its CLI is running, rather than after a pause. A second Enter can now answer its first question, such as whether to trust the folder.
- In the needs-you view (`ctrl+a W`), a session that shows by itself takes keys once you've stopped typing for half a second, not 1.5 seconds.
- When a ticket waits for you to look at what a sandboxed session committed, `y` in its pane is the yes, not Enter, so opening the ticket with Enter pressed twice or held down can't start it outside the sandbox.

## 0.1.73 - 2026-12-28

- Adding an agent under a closed one's name starts a new session, in Claude or Codex, instead of bringing the old conversation back or being refused. When that name has an old chat, the Add form shows a Chat row: "Start new", or ←/→ to resume the chat, with its CLI and role. `taskman add --agent` starts new too.
- An old chat is never forgotten: closing a second agent of the same name, or renaming one to a closed agent's name, used to drop the chat kept under it. An agent can now be forked into a closed agent's name as well.
- Ask a project's agent to "clear the merged tickets" and it knows the command: its startup instructions now name `taskman close --merged`, which stops the merged tickets' sessions and removes their worktrees and branches where nothing would be lost. They also say that closing in taskman changes nothing in the tracker, so the agent asks when "close the ticket" could mean either. Whether it may run the command is still up to the session's permission settings.
- The guide defines ticket, agent and session once, near the start, and taskman uses the three words the same way in the guide, the README, on screen and in agents' instructions.

## 0.1.72 - 2026-12-27

- When the connection to your box drops, `taskman remote attach` puts your terminal back before it says so. It used to leave the box's screen up with the cursor hidden, and moving the mouse typed codes into your shell until you ran `reset`.
- A Local files board with the usual columns works in a clone, where git leaves out the empty columns: `taskman move` makes the column it needs, a new ticket goes in `todo/` and never in `done/`, and the Add form lists the open tickets.
- `taskman events` still tells, after a ticket closes, what changed before it did, so an agent hears of a merge whose ticket was closed before its next `taskman events --wait`.
- When `gh` is logged out or removed while taskman runs, a notice says that PRs are hidden and what to do, rather than the PR rows and panel going without a word. `ctrl+a r` then brings them back in every project, not only the selected one.
- When `gh` fails without printing anything, a GitHub Issues ticket's panel and `taskman status` say so, rather than showing an empty error.
- PRs load in a repository whose remote uses an SSH alias such as `git@github-work:acme/web.git`: the PR panel and `taskman status` said "error connecting to github-work".
- `taskman add --new Fix login`, without quotes, is refused and says to quote the title, rather than creating a ticket called "Fix" first. So is an option in the title's place (`--new --codex "Fix login"`), and nothing is created when a ticket named beside `--new` is wrong.
- `taskman close --merged` closes a ticket only when its own PR merged. It also closed one still being worked on when another ticket's merged PR mentioned its key; it now says so and leaves the ticket open.
- `ctrl+a t` asks before handing off a session that is working or needs you, as `ctrl+a R` does: its current turn ends there. It used to stop it at once.
- The quit dialog names the sessions that are working or need you, whose turns quitting cuts short. It said only that sessions resume.
- Adding a closed agent back in the other CLI is refused, naming the one its conversation is in. It started a new conversation and forgot the old one, which happened to Codex agents by default, as the form starts on Claude.
- Enter on a session that is back from another terminal starts it even when `claude --version` is slow to answer. It did nothing when that took longer than about 0.3 seconds.
- Closing a sandboxed ticket says that uncommitted files, stashes and other branches are only in its kept clone, in the dialog and beside the command that deletes it.
- The dialogs for a session's new ticket or agent name the project, and for a ticket where it would be created (`acme: GitHub Issues (acme/web)`), so agents called the same in two projects can't be mistaken for each other.
- When a session asks you to approve a new ticket, an agent, a project or a message board decision, taskman rings the bell and, if you're away, shows a desktop notification (`ENG-61 needs you: a new ticket to approve`), as it does for a permission prompt. Before, nothing told you, and the session's command gave up after a minute.
- `ctrl+a W` says how many requests wait for your approval (new tickets, agents, projects, decisions), rather than "Nothing needs you now" while their dialogs wait for you to leave the view.
- A Claude session with a permission prompt open stays "needs you" while its other subagents and background tasks go on. When one subagent waited on a prompt and another finished meanwhile, the session went to "working" or "your turn", `ctrl+a w` said nothing needed you, and the session could be put to sleep with the prompt open. A tool that the one asking runs beside its prompt can still show it as working for a few seconds, until Claude's reminder; if the session itself then goes on, the prompt can still be missed.
- `taskman status` gives a session's state as the sidebar shows it: "working" once you've approved a permission prompt, not "needs you" until the command ends, and "exited" once its CLI was killed or crashed, not "working" for good.

## 0.1.71 - 2026-12-27

- **A message board for a project (`taskman posts`):** sessions and you can leave each other short posts with replies: claims, findings, questions and decisions. A session's decision goes up only once you approve it in taskman, which shows the full text. One session can fill only its share of the board. Off by default: turn it on in the project's settings, under Message board. Agents aren't told of it yet, so ask one to use it.
- **Codex sessions can post on a project's message board:** they have two tools for it, `add_post` and `add_reply`, as Codex's sandbox stops `taskman posts` from writing. A decision still goes up only once you approve it in taskman. Restart a Codex session that was already running to give it the tools.
- A script to use `/voice` on a remote box with your Mac's microphone and speakers, over ssh: `voice.sh`, in `contrib/remote-voice` in the repository. It's run by hand, apart from taskman.
- **Typing can't approve a session's request by accident:** the dialog for an agent, a new ticket or a project counted 1.5 seconds from when it opened, so if you were typing a sentence as it appeared, the Enter at its end could approve it. It now waits until you've pressed no key for 1.5 seconds, and takes the Enter that ends a sentence for just that: pause, and press it again to approve.
- **Enter approves a request only once all of its text has been on screen,** in every such dialog. Until then it goes to the first part you haven't seen, and the mouse wheel scrolls too. A role, title or description over 20,000 characters, too long to show whole, is refused. What a dialog shows is what is used: characters in a new ticket or a role that no terminal draws no longer reach the tracker or the agent. In a terminal too small to show the text, taskman asks you to make it larger.
- **One session can't keep you in dialogs:** at most 10 of its requests wait for you at a time, and the same one is asked about once. When several wait, `ctrl+x` declines all of them, and any more for 5 minutes or until you send that session a line.
- **Closing a ticket no longer deletes two kinds of work without a word:** edits stashed by a rebase or merge that stopped part-way (`--autostash`), and files in the folder of a submodule that was never checked out. `git status` shows neither. The worktree now stays, and taskman says why; any rebase or `git am` still in progress keeps it, with edits stashed or not.
- Tickets added together all start from the latest main: their fetches of `origin` ran at the same moment and got in each other's way, so all but one could start from the main checkout's `HEAD`, unfinished work included.
- A ticket no longer opens in another open ticket's worktree when that one's branch names it too, as `ENG-60-follow-up-to-eng-52` does ENG-52: it gets a worktree of its own.
- A ticket whose worktree couldn't be made shows `▲ needs you`, counts as such and is listed by `ctrl+a w` with the reason, rather than looking new or idle; `taskman status` says why and what to do, also in `--json` (`worktree_error`, `worktree_note`).

## 0.1.70 - 2026-12-22

- When making a ticket's worktree takes longer than 5 minutes and taskman stops it, the half-made folder is removed, even a big one. It could stay behind, and trying again then said that the folder already exists. If something can't be removed, the error now says what is left and what to do.

## 0.1.69 - 2026-12-22

- `taskman remote login`, on a PC whose saved login turns out to be another service's or can't be used, says so and to log out first, rather than to try again.
- An agent told of a message whose file can't be opened now hears that it couldn't be read and still waits, with the reason, instead of that it was read already.
- `taskman --help` lists every `taskman remote` command, and says that `taskman service` runs on a Mac too.
- Claude agents keep hearing of merges, checks, reviews and sessions that need you for as long as they run. They were told to follow `taskman events` with Claude Code's Monitor tool, which now ends after 30 minutes at most, so they stopped hearing of anything after that. They now run the new `taskman events --wait` in the background: it prints what changed since the session's last wait, or waits for the next change, and wakes the agent. Nothing is missed or told twice in between, and a quiet project costs no turns. Running agents pick it up when their session next starts (`ctrl+a R`). `--follow` works as before, for shells and scripts.
- Codex sessions can now message Claude ones in their project, and be answered: `taskman send`, and the `send_message` tool in Codex, reach a session in either CLI. The Claude session is told without anything being typed there, reads the message with `taskman read N`, and is started if it isn't running. It needs Claude Code 2.1.83 or newer.
- An agent in Claude Code now also hears from taskman, once, when a Codex ticket it messaged finishes, needs you or ends without answering.
- When you stop Claude Code with Esc or ctrl+c, the sidebar shows it at once with Claude Code 2.1.335 or newer.

## 0.1.68 - 2026-12-22

- `taskman remote park` puts away a box you won't need for a while, on a hosting service that offers it: the service keeps a copy of the box's home folder and removes the machine, and `taskman remote up` brings the box back from that copy. What's outside the home folder, such as packages you installed, is lost. It names the sessions still at work and asks first, then gives you a link: nothing happens until you confirm there, in a browser, with what's kept, what's lost and what it costs in the service's words. `taskman remote status` shows a parked box's copy.
- `taskman remote delete` shows what the service says about the delete, when it says anything, beside the link you confirm it at.
- `taskman remote stop` no longer says that your box is running when someone started it again before the stop was done, as that start can still fail, nor that the box was stopped already when the service didn't say so. It points to `taskman remote status` instead.
- `taskman remote up` no longer undoes a stop someone asks for while it runs, from another PC say, on a hosting service that can tell such a stop from a box that stopped by itself. It says so and ends (exit 4; run it again to start the box), or, when the stop is waiting for the box to finish starting, says that the box stops again once it's up.

## 0.1.67 - 2026-12-21

- The GitHub panel now comes up by itself when a project gets a GitHub remote after taskman started, within about a minute while one of its tickets is selected; before, it took `ctrl+a r`, opening Settings or a restart.
- `taskman remote update`, run on your own PC, updates the taskman on your box: it installs the latest release there and restarts taskman into it, asking first when sessions are working, need you or have background tasks, and says which version runs afterwards. It works with boxes on an older taskman too.
- `taskman status --json` gives a session's `background`: how many tasks, such as subagents, its CLI still ran when its turn ended.
- Agents can message Codex sessions: `taskman send ENG-61 "..."` from a Claude session, or the `send_message` tool Codex sessions now have. The message comes in as a turn of its own, leaves what you're typing alone, starts the session if it isn't running, and is kept until it's read. Codex sessions can't message Claude ones yet. Sessions have it from their next start.
- `ctrl+a d` and the board beside an agent show what `taskman send` carries: `→ two` once it's sent, `← one` once the session has read it, each with its first line.
- `taskman remote stop`, when it waited for a create that then failed, says that you have no box, not that your box is stopped.

## 0.1.66 - 2026-12-21

- The new project form lists folders as you type the path, starting with your home folder's: repositories come first, ↑/↓ choose, and Tab or Enter fills the folder in. Typing or pasting a full path works as before.
- With no projects yet, Enter on the welcome screen starts Claude in your home folder, or Codex if only that's installed: it adds a project called `home` with an agent, `main`, and puts you in its session. `ctrl+a P` still adds any other folder.
- A sandboxed ticket that can't have its clone because a project's folder holds the place it would go (your home folder as a project, say) now says so, and what to do.
- `taskman project add PATH` adds a folder as a project from a shell or a session, with its first agent if you name one (`--agent NAME --role TEXT`). A session's request waits for you: taskman shows who asks, the full path, the name and the agent, and adds it when you press Enter.
- The dialog that asks you to approve an agent scrolls through the whole of a long role, instead of cutting it at 600 characters.
- `taskman add --asked-by-agent` says that an agent asks for a new ticket or agent though the command runs in a plain shell, so taskman shows it to you before creating it, as it does for a session's. It's for programs that run taskman on an agent's behalf.
- **Experimental:** `taskman remote` drives a box of your own on a hosting service that runs taskman. `login` and `logout` sign this PC in and out, through a code you approve in a browser, with the login kept in your keychain, or a private file where there is none; the first `login` asks for the service's address (or takes `--url`) and saves it as `remote_url` in config.json. `status` shows the box's state, why it last stopped, its deadline, the month's use against your cap and new logins (`--json` for scripts), and `taskman remote` alone says where you stand and what to run next. `up` creates your box the first time, once you've said yes to its price (`--create` skips the question), starts it when it's stopped, and attaches, offering a faster type for one start when there's no room for yours. `stop` stops the box and waits until it has. `delete` deletes it once you confirm in a browser, through the link it prints. `attach` takes you into taskman on your running box over ssh, with a key, certificate and ssh config of its own, leaving `~/.ssh` alone. `run` runs `status`, `events`, `add`, `close` or `wake` there from this PC, such as `taskman remote run -- status --json`, for a script or an agent as much as for you, and never starts the box or moves its deadline. `ssh-config` writes an ssh config for your running box and prints a command each for `ssh`, `scp` and a port forward that uses it. `taskman uninstall --purge` removes the login too. `taskman remote` does nothing until you log in to such a service, and hasn't been tried from macOS on a real box yet.

## 0.1.65 - 2026-12-21

- On Linux, `taskman attach` starts the background service again when it's stopped just as you attach, as can happen seconds after a boot, instead of ending with nothing said. It does so once, and not after you quit taskman.

## 0.1.64 - 2026-12-20

- Sandboxed sessions are chosen per session (experimental, Linux): a project's Sandbox setting is now the default for new sessions, and the Add form has a Sandbox field to choose for each ticket. Agents run normally beside sandboxed tickets, also in a project sandboxed by default, so an agent that coordinates them keeps working. In a project that already had Sandbox on in 0.1.62 or 0.1.63, the agents, and the tickets added before Sandbox was on, still don't start after the update until you press `ctrl+a S` once on each, which runs them normally and keeps their conversations. `ctrl+a S` restarts a session sandboxed, or normally, in a new folder with its branch carried over. The session's header says `sandboxed`. A sandboxed session's `git push` now says it can't push, rather than failing with git's unpack error.
- A normal ticket that works on, or starts from, a branch a sandboxed session worked on waits for Enter before its worktree is made and its session starts, so you can look at what was committed first. This covers a ticket you closed sandboxed and add again.
- Turning Sandbox on no longer keeps the links in `~/.claude` as yours whatever you answer: it lists those not kept yet, `y` keeps them and Esc keeps none.

## 0.1.63 - 2026-12-18

- Sandboxed sessions: a ticket added before Sandbox was turned on now says what to do when it doesn't start (turn Sandbox off, or close it and add it again), and turning Sandbox on names such tickets. A session that switches its clone to another branch, or detaches its HEAD, is said to have left its ticket's branch, as what it commits there isn't fetched; and closing a ticket whose session deleted or renamed its branch keeps the clone at once, saying why, instead of retrying forever.
- Sandboxed sessions: when Ubuntu's AppArmor stops bubblewrap, the start's refusal no longer tells you to turn off Ubuntu's user-namespace restriction for the whole machine. It points to the guide, which gives an AppArmor profile for bubblewrap alone and says what it costs. Elsewhere it says what keeps user namespaces off, such as Debian's `kernel.unprivileged_userns_clone=0`, rather than telling you to turn them on.

## 0.1.62 - 2026-12-18

- 0.1.61 was not released; its changes are here.
- Sandboxed sessions, experimental and Linux only: turn **Sandbox** on in a project's settings and each ticket's Claude session works in a clone of its own, in a bubblewrap jail with Claude Code's sandbox inside it. It can't see your checkout or most of your home folder, its commands reach only the hosts you list under Also reachable, and taskman fetches its commits back into your repository at the end of each turn. Closing the ticket keeps the clone and says where it is. Off by default; see the guide's "Sandboxed sessions" for what a session can reach and what to do when a start is refused.

## 0.1.60 - 2026-12-17

- The close dialog (`ctrl+a x`) opens at once and checks the ticket's worktree in the background; on a big worktree taskman used to freeze for seconds before it appeared. Removing the worktree is offered once the check is done.

## 0.1.59 - 2026-12-16

- On a busy machine, a session's turn is less likely to be missing from its log: the hook that writes it keeps its git calls within a deadline from its own start, however slow it was to start: 1.5 s of the 3 s Codex gives a hook, 2.5 s of Claude Code's 5 s.

## 0.1.58 - 2026-12-16

- A second layout, Tiles: every project as a tile with what needs you, then a project's agents and tickets as cards, then one session at the full width. Pick it in Settings → General → Layout, or switch either way with `ctrl+a L`; Enter zooms in, Esc (`ctrl+a Esc` in a session) zooms out. The sidebar stays the default.
- In the needs-you view (`ctrl+a W`), typing to a session that runs in another terminal no longer keeps it shown: it still gives way to one you can answer here. Agents by the same name in two projects by the same name are told apart, as their sessions' names are.
- Connections to Jira, Linear and GitHub releases now use hybrid post-quantum key exchange (X25519MLKEM768) with servers that offer it, which protects what they carry today from decryption by a future quantum computer. taskman's TLS now runs on aws-lc-rs instead of ring.
- If HTTPS to a self-hosted tracker starts failing after this update, check the network equipment in front of it: an old firewall or proxy can drop the larger first TLS message that post-quantum key exchange sends.
- Settings and the Add form keep their size as Tab moves through their fields: a field whose keys take another row, or that lists choices under it while it's focused, no longer makes the dialog grow and shrink.

## 0.1.57 - 2026-12-16

- Closing a ticket deletes only the ticket's own merged branch with its worktree, never another branch its session checked out or renamed there. It also always keeps the default branch (`main` and `master` when git doesn't know it), the branch the repository's HEAD names, a branch that's a link to another (made with `git symbolic-ref`) and one checked out in another folder. The toast says which branch stayed and why. Before, removing a worktree could delete main.
- `ctrl+a W` opens the needs-you view: the sessions that need you in the sidebar and the one shown live in the pane, where your keys answer its prompt; `ctrl+a ↑`/`↓` shows another, and the next one shows once it's answered.

## 0.1.56 - 2026-12-13

- `taskman service install` on macOS no longer crashes when the shell has an environment variable that isn't valid UTF-8.
- A relative `TASKMAN_CONFIG`, `CLAUDE_CONFIG_DIR` or `CODEX_HOME` is now read from the folder taskman (or `taskman resume`) is started in, by its sessions too: they get the full path, so `taskman status` and `taskman add` in a worktree read the same accounts file as taskman, and taskman finds the sessions' transcripts. A token saved to a file under a relative `TASKMAN_CONFIG` before this needs pasting again in its account's form for its sessions to read it.

## 0.1.55 - 2026-12-11

- A long ticket or PR open beside a busy session takes far less CPU: the tracker and PR panels keep their lines between frames instead of rebuilding them up to 60 times a second.

## 0.1.54 - 2026-12-10

- A project can work as its own GitHub account: pick it under GitHub, **gh account**, in the project's settings, from the accounts `gh` (2.40 or newer) is logged into. The PR panel, GitHub Issues and the project's sessions then use it, whatever gh's active account is, and taskman never switches it. Sessions get the account's token from gh as they start, so `gh` in them, and `git` over HTTPS through gh's credential helper, act as that account.
- An approved PR's mark is now `✓`, as on passing checks. The heavy `✔` it replaces is drawn two cells wide by some terminals, over the letter after it (`✔ppr` for `✔appr`).

## 0.1.53 - 2026-12-10

- In the background service, `ctrl+a q` now offers `d` to detach the terminal you pressed it in, leaving taskman and its sessions running; Enter still quits. taskman says how to detach the first time a terminal attaches. In the service, desktop notifications now follow your terminal's focus, as in a tmux with `focus-events` on.

## 0.1.52 - 2026-12-10

- In the background service (`taskman attach`), bold text keeps its colour: the selected card's name and the `ctrl+a` badge no longer turn brighter or grey in terminals that show bold in bright colours, such as Windows Terminal.
- The background service names its tmux server by its socket's whole path, so a `TMUX_TMPDIR` folder removed while it runs no longer has it reach another tmux server in /tmp. A build from source names its service's tmux `taskman-dev`, so it never reaches a released taskman's service; after switching between a release and a build from source, run `taskman service install` with the one you now use and start the service afresh once (quit taskman in it, then `taskman attach`), as `taskman attach` and `taskman service status` say.
- Stopping the background service now ends its tmux server also when the server's socket was removed, instead of leaving it and its sessions running.
- In the background service, taskman crashing is no longer reported as "the tmux server ended" when the server's socket was removed.
- In tmux, taskman asks the terminal for its colours again when you attach (it gets the focus back or a new size), so the background service, started with nobody attached, draws in your terminal's colours once you attach; its sessions are told them when they next ask (Claude Code and Codex ask as they start).
- The background service: `taskman service install` checks that the service's login shell sets your projects' token variables, and names those set in your shell but missing in the service's, and the login file to add them to (`~/.profile`, `~/.bash_profile` or `~/.zprofile`). A missing token variable in the service, or in a command one of its sessions runs, now names that file and says to quit taskman and run `taskman attach`. The guide says which tokens work in the service: a file kept by the account form on Linux, where it can start at boot, and the Keychain on a Mac.
- The background service runs its tmux server as its own child rather than as a daemon, so on macOS a service that's killed outright no longer leaves tmux running with taskman and its sessions in it. When tmux's server ends by itself, the service's log says how (its exit status, or the signal that ended it). If you set XDG_STATE_HOME, set it in your profile too: `taskman attach` now needs the service to use the same state folder as your shell, and says what to do when it doesn't.

## 0.1.51 - 2026-12-09

- On a Linux server with systemd, `taskman service install` runs taskman in the background, in tmux, from boot and with nobody logged in (with lingering on, which install turns on where the system allows it), restarting it after a crash; `taskman attach` attaches to it over ssh, starting it if it's stopped. `taskman service status` and `uninstall` go with it, and `taskman uninstall` removes the service too. Needs tmux 3.2 or newer.
- On macOS, `taskman service install` runs taskman in the background, in tmux, as a LaunchAgent: it starts when you log in and stops when you log out, restarting it after a crash, and `taskman attach` attaches to it, over ssh too. `taskman service status`, `uninstall` and `taskman uninstall` work there as on Linux.

## 0.1.50 - 2026-12-07

- Update serde_json, so a crafted JSON reply from a tracker or GitHub can't crash taskman.

## 0.1.49 - 2026-12-05

- A limit of your own on each CLI's usage stops its sessions: when Claude's or Codex's week reaches the percent you set in Settings → General (on a Claude login with a monthly spending cap, when the month's spend reaches the cap), every session of that CLI stops once its turn has ended, project agents and the one in front of you included, and none starts by itself: press Enter in one to start it. What you add yourself starts too (a ticket or an agent from the Add form, a fork, an agent's request you approve); what an agent adds waits for you. A turn that's running finishes first, so usage can end past the limit, and what a turn left running (subagents, background commands, a dev server or a watcher under the session) keeps its session up for at most an hour from when the limit was reached. A stopped session's pane keeps what it last showed, the text in its prompt included. `taskman wake` is refused meanwhile, the other CLI's sessions run on, and the footer marks the number: `Claude: 83% (limit 80%, resets in 2d 4h)`. A spending cap set in the last version now stops Claude sessions at 100% of it: raise it or empty it in Settings if you want only the number.
- Settings → General has one row for a limit on each CLI's usage, **Claude limit** and **Codex limit**, in place of the three "Claude spending cap" fields. On a login that reports usage limits it's a percent of the week's limit, with where the week stands now under it; on a Claude login that reports none it's the monthly cap in dollars, with **Resets on day** and **Spent so far** under it once one is set. A row shows only for a CLI you have sessions in, and a login with usage limits no longer gets fields that take dollars: a cap set there before is kept, not in use, with a **Monthly cap** row to remove it. The footer's estimate of the spend now waits for a response that brings a cost and no limits, so a cap alone shows nothing.
- A usage limit in the config file that isn't a valid value (`"claude_cap_usd": "500"`, `"claude_cap_day": "15"`) no longer stops taskman from starting. It's read as not set, taskman says which at start in a notice that stays until you press a key, and the next save of Settings → General takes it out of the file. A reset day outside 1 to 31, which was read as the nearest valid day, is now the first of the month and said the same way.
- A session whose turn left subagents or background commands running in Claude Code is no longer put to sleep under them: taskman waits for them to report back, for up to an hour.

## 0.1.48 - 2026-12-03

- Show an estimate of the month's spend against a cap, for Claude logins that report no usage limits (an Enterprise seat with a monthly spending cap, say), where the footer's usage line had nothing for Claude. Set **Monthly cap ($)** in Settings → General and the footer shows what your Claude sessions cost this month as a share of it: `Claude: ~43%`, and `Claude: ~94% (resets in 3d)` from 90%. It's taskman's own count of what Claude Code says each session cost, at list prices, for the sessions taskman ran on this machine: set **Spent so far ($)** to what `/usage` says and it counts on from that. The cap resets on the day of the month you choose (the first unless changed), at this machine's midnight. A login that reports limits keeps showing those. To count it, taskman keeps a local record of what each Claude session reported it cost (numbers only, in its state folder, for two months), cap or no cap.

## 0.1.47 - 2026-12-01

- The footer's usage line names each CLI and is shorter: `Claude: 25% · Codex: 14%`, with a limit's reset shown once it's at 90% or more. With a session selected whose CLI hasn't reported yet, it says so (`Codex: no reading yet`) rather than leave the other CLI's number to be read as this session's, and a resumed Codex session shows its last reading, with its age, before its first turn.

## 0.1.46 - 2026-12-01

- The footer shows how much of your subscription's usage limits is used and when each resets, as Claude Code and Codex report it: `week 25% used, resets in 2d 4h`, with the five-hour limit where your plan has one, each CLI's account named when sessions run on both, and the reading's age once it's over 15 minutes old. A status line of your own still shows in Claude sessions: taskman's saves the limits, then runs yours. In a project whose settings mention a status line, taskman leaves Claude Code's alone and those sessions report no limits; see "Usage limits" in the guide.
- taskman's own git commands find a ticket's worktree in the repository's own records instead of going by the `.git` file in the worktree's folder, and name the repository's git folder on every call. A worktree no record names (one moved by hand, say) gets no git from taskman until `git worktree repair` is run there, and the message says so. `taskman status` and the other commands learn which project a folder belongs to the same way, without running git in it, and the PR lookup names the repository itself, so `gh` no longer runs in the checkout. Your hooks, ssh command, credential helper and filters apply as before; the file monitor and commit signature checks are off for taskman's own calls, which don't need them.
- A session's hooks are told which session they're for on their command line, written when taskman starts it: where its status goes, its folder and project, its name and which start it is. Sessions that were already running when taskman updated keep reporting as they did.
- Closing a ticket keeps a worktree that holds a repository of its own (a submodule that's checked out, or one a session made there and added), and says so: "it has 1 nested repository (not checked)". taskman's own git no longer looks inside one, and its fetch leaves submodules alone.

## 0.1.45 - 2026-11-25

- `taskman events` no longer tells a PR closed a second time when a PR list still said it was open after the close; a PR that's reopened and merged while another is shown is told merged.
- `taskman events` no longer misses a PR's merge or close when the ticket's memory of 50 PRs is full, or fills during the lookup, and the lookup that finds it lists a new PR first.
- Jira and Linear connections fall back to the next address when IPv6 is down, and the bundled certificates drop six roots Mozilla no longer trusts for websites (ureq 3.5.2, webpki-roots 1.0.12).

## 0.1.44 - 2026-11-24

- `taskman wake KEY` starts a ticket's sleeping session again in its own pane, as selecting it does, without switching your view, and answers once the session is up, so an agent can message a session taskman put to sleep instead of waiting for you to select it. Sessions run it without a prompt, in their own project only. It doesn't start a session handed to another terminal, one that ended, or a Codex session. The guide now also says that Claude Code's messaging between sessions isn't limited to a project.
- Claude sessions can no longer edit taskman's state folder or config with their file tools, or read its saved tokens, in any permission mode. taskman's own commands still work from a session. It's hardening, not a sandbox: a command Claude doesn't recognise (`cp`, `mv`, a script, `python3`) isn't covered.
- `taskman events --follow` prints a line for each change in the project's tickets: their PRs (opened, closed, merged, checks passed or failed, approved, changes requested, new comments) and their sessions (needs you, finished its turn, ended), as taskman sees them, so a project agent running it with Claude Code's Monitor tool hears of merges, failures and reviews without asking. It prints ticket keys, PR numbers and fixed words only, never a title or a comment's text, and agents' startup instructions mention it. Without `--follow` it prints the latest 20.

## 0.1.43 - 2026-11-23

- The install script and `taskman update` now accept only an attestation signed by the release workflow run from the tag of the release being installed, no longer one run from `main` or from another version's tag. Every release but v0.1.26 was signed from its own tag, so only installing v0.1.26 by name (`TASKMAN_VERSION=v0.1.26`) with `gh` logged in is now refused, with a message that says why.
- A session's hooks keep to their time when git hangs: the git calls at a turn's end are over within 2.3 s and at a prompt's start within 0.8 s, where stopping a hung git added a quarter of a second per call (2.75 s at a turn's end, close to the 3 s at which Codex ends a hook). A slow git at a turn's end still gets 0.8 s to answer while there's time left; at a prompt's start, where it only reads the current commit, 0.55 s. A git or gh that ends when asked at its time limit no longer costs that quarter second either.
- A hook that Claude Code ends at its time limit now stops the git it was waiting for itself, whatever Claude Code's own cleanup reaches. Codex ends a hook with a signal nothing can catch, so there a hung git is stopped by the hook keeping to its time; if Codex ends the hook first anyway (on a paused or overloaded machine, say), git runs on until it ends by itself.
- With "Keep awake at most" set, a new session that hasn't had a turn since it started, such as a ticket an agent just added, is no longer put to sleep half a minute after it starts: the limit leaves it for 10 minutes after it starts or was last selected, so the agent's first message reaches it. Sessions that resume their conversation sleep as before.
- `taskman status` names what it failed to fetch because of a bug, and exits 1: with `--all-projects`, a project or ticket (`failed_projects`, and `failed` under a project, in `--json`), which it left out; for a stacked ticket, its base's PR (`failed` in `--json`), whose stack it showed as unknown. Both exited 0.
- `SSL_CERT_DIR` holding only separators (`:`) counts as unset, as it does for the TLS library: taskman trusts the system's store and its own bundled certificates then, as with the variable unset, where it trusted the system's store alone, and a certificate error no longer says the variable is read instead of the store.
- `taskman status --json` gives a ticket's file, its worktree and the project's folder exactly as named: a name holding a zero-width, bidirectional or other invisible character used to come out without it. `taskman move`'s and the TUI's messages name a board's file and columns exactly too (two spaces stayed one), as do the toasts that show a reply, and folder names that aren't UTF-8 print distinctly (`\xff`) instead of alike.
- The Hangul filler characters in tracker and PR text are kept only in the Korean syllables they complete, as emoji selectors and joiners already were: elsewhere they can hide text.
- `taskman move` refuses a column name that could mean two columns (`TODO` beside `todo` and `Todo`, or `doing` beside `02-doing` and `doing`), listing them as you can type them, where it took the first; a name ending in `/` means that folder only (`doing/`); and an empty name gets its own message.
- In a session taskman started, every taskman command keeps to the session's project and no longer names the other projects: `--project` for anything but the session's own gets one refusal, the same whether that project exists, and a key with another ticket prefix gets one too, the same whether another project has the prefix. `taskman close` and `taskman resume` are now kept to the session's project as well; put `env -u TASKMAN_REPO` in front to go wider, as your permission settings decide. From your own shell the messages are as before.

## 0.1.42 - 2026-11-19

- Requests to Jira and Linear are more reliable: ureq 3.5.1 fixes connection reuse and, on macOS, responses lost when a closed connection refused a timeout change.

## 0.1.41 - 2026-11-09

- A folded project's header shows the working spinner while one of its sessions is working, so it no longer looks the same as a project whose sessions are all idle. The `●` for a session that needs you, or finished a turn or ended since you looked, still wins over it, and the `↑ N more` and `↓ N more` rows of the sidebar and the find picker follow the same rule.
- The title form keeps a fix command whole, such as `gh auth refresh -h github.com` after a long repository name, and shortens the text before it instead. A ticket's own title cut at its length limit no longer gains a column when an emoji loses its text-style selector in the cut, so saving it unchanged doesn't shorten it again.
- Without a remote, closing a ticket while the main checkout's HEAD is detached no longer keeps its worktree for commits that are on another branch, and a tag named like the main checkout's branch no longer makes that check fail or the Add form call the branch `heads/main`.
- A local branch named like one of origin's (`origin/main`, `origin/<branch>`) no longer makes the Add form, the stack hints and the sidebar show `remotes/origin/main`, nor makes creating a ticket's worktree fail with "ambiguous object name".
- When Jira or Linear fails on its side (HTTP 500 or more), the tracker panel says taskman tries again on the next refresh, as it does when the tracker can't be reached, rather than to try again later.
- After taskman was killed or crashed, a start that fails before it opens (no terminal, as with `ssh host taskman` without `-t`, or a tickets.json it can't read) no longer uses up the "didn't quit cleanly" notice: the next start that opens still shows it.
- For bash on macOS, the install script and the "isn't set" token error name the startup file bash actually reads (`~/.bash_profile`, `~/.bash_login` or `~/.profile`, whichever comes first), so adding the line no longer creates a `~/.bash_profile` that stops bash reading your `~/.profile`. `taskman uninstall` tells fish users where fish keeps what they added: universal variables and `$fish_user_paths`, with the command that takes the folder out.
- A project's name, a folder, and a ticket's title and link stay on one line, even if they hold a line break, in what `taskman add`, `close`, `title` and `move` print, in the replies taskman gives them, and in a project agent's and a ticket's startup instructions. A folder is named exactly as it is, spaces included: only a line break, a backslash or a character that can't be seen shows as an escape, such as `\n`.
- The command taskman gives for removing a worktree that git never finished making now names the repository (`git -C <repo>`), as the one for unlocking a locked worktree already did. Both name the folder only when it can be copied as it is; otherwise they say to take it from `git worktree list`.

## 0.1.40 - 2026-11-08

- A git fetch or other git command that taskman stops at its time limit is asked to stop first, so it no longer leaves a ref or index lock that fails your next git command there. A command still running when you quit no longer leaves what it started running in the background.
- When a session asks for another project and is refused, the message no longer promises that Claude asks you first: it says your permission settings decide, as auto mode or a rule of yours can let `env -u TASKMAN_REPO` through unasked.
- `taskman status` and `taskman resume` keep a project's or agent's name, a folder and a session's message on one line, even if it holds a line break, and so do the errors any command gives when it picks or refuses a project.
- `taskman close` and `taskman title` read a ticket only from a whole argument: a number, a key, `'#52'` on GitHub Issues, or a link that names the ticket. A key inside a phrase, like `taskman close "Fix ENG-52 now"`, used to close ENG-52 and is now refused, and so is a GitHub link to another project's issue, naming that project.

## 0.1.39 - 2026-11-08

- `taskman status --all-projects` shows every project from any folder. A session taskman started is refused unless the command has `env -u TASKMAN_REPO` in front, which Claude asks you about first (in Codex, its sandbox and approval settings decide).
- `taskman status` keeps a project's or agent's name, and a folder's, on one line even if it holds a line break.

## 0.1.38 - 2026-11-06

- `ctrl+a d` now shows what Claude Code sessions said to each other, mixed in with the turns: `← lead` a message that arrived, `→ lead` one it sent, with its first line. A turn during which the session's branch reached origin says `on origin`, in Codex too.
- The board beside an agent shows each ticket's latest message for an hour after it was sent or received.

## 0.1.37 - 2026-11-06

- Jira and Linear connections now trust the system's certificate store as well as the bundled list, so a tracker behind a private CA or a re-signing proxy works. `SSL_CERT_FILE` and `SSL_CERT_DIR` work too, and replace what's trusted. A certificate that still isn't trusted says what to do about it, rather than `UnknownIssuer`.
- Pointed at Jira Data Center or Server, taskman now says it works with Jira Cloud only when it can tell, rather than that the ticket wasn't found or the credentials were rejected. Once it knows, or once Jira asks for a CAPTCHA, it stops sending logins that can't work.
- A ticket can have a title of your own: `ctrl+a e` sets what its card shows under the key, in place of the tracker's, and saving it empty goes back. It stays in taskman, and a session can set its own ticket's with `taskman title "..."`.
- A ticket's card now says `⚠ no tracker title` when taskman can't get a title from the tracker, rather than showing nothing.
- Commands take `--` to end their options, so a script's text can start with a dash: `taskman title -- "$TITLE"`.
- On GitHub Issues, `taskman close` now takes an issue's link and `'#52'`, in quotes, as `taskman title` does. Unquoted, the shell reads `#52` as a comment.

## 0.1.36 - 2026-10-31

- `ctrl+a f` forks a session into a new agent that starts with a copy of its conversation so far, in the same CLI, while the original carries on; sessions ask for one with `taskman add --agent NAME --fork KEY`, which waits for your approval.

## 0.1.35 - 2026-10-28

- `ctrl+a Z` folds every project in the sidebar, or unfolds them all when they're all folded already.

## 0.1.34 - 2026-10-28

- `ctrl+a d` lists what the selected session did, a row per turn, newest first: how long ago, the files it changed or committed, its commits and the first sentence of the CLI's last message, for Claude Code and Codex sessions. Enter shows a turn's whole message, its Markdown as plain text; ←/→ show the next session's without closing, and `g` goes to it.
- The `ctrl+a` menu lists the everyday keys a row for each kind: New, Go to, This ticket, Open, Session, Look back (what the session did, its history, scrolling back), Panels and General, with `? help` in the footer. `ctrl+a ?` (Help) lists every key in the same groups and words; no key changed.
- `ctrl+a /` is now called find rather than jump, in the menu, Help and the box itself. While its box is open in the sidebar, the footer lists its keys, Esc to close first; the empty box says what it finds (a key, title, name or project). No key changed.

## 0.1.33 - 2026-10-25

- The footer counts what needs you apart from what finished (`▲ 1 needs you · ● 2 finished`), as `ctrl+a w` lists only the first and now says where the others are. On a ticket whose tracker or PR panel can't show, the first `ctrl+a j` or `ctrl+a g` says why instead of silently turning the panel off. Settings' first item is called General, and Help lists everything in Settings and points to Help & feedback.
- Closing a ticket, or deleting its project, now deletes the copy of its session's history that `ctrl+a v` saved, and its owner file, from taskman's state folder; they used to stay forever.
- In a repository with no remote, closing a ticket no longer says the worktree has "unpushed" commits it never had: a commit counts once it's on the branch the main checkout is on, so a worktree whose branch you merged into it is removed with its branch, and one that isn't says `it has 2 commits not on main (no remote)`.
- After `ctrl+a PgUp`, PgUp/PgDn, ↑/↓ and Home/End keep scrolling the session's history without the prefix, and Esc or typing returns to the bottom; a page is now the pane's height less a line, how far back you are shows in the header instead of over the session's top row, and a scrolled-back session keeps its place when the pane changes size.
- `ctrl+a /` works with the sidebar folded, at any window width: the jump box opens over the screen, listing the matching cards with their project, title and state.
- On a light terminal, the selected card's name, focused labels, titles and the other cyan text are a dark teal, readable on the light selection, instead of cyan, which was too faint. On a darker light grey, or when the terminal doesn't say its background, they're navy.
- In a narrow window the footer's waiting count drops the finished turns, then its words (`▲ 2`), rather than disappearing, and `ctrl+a ctrl+a` no longer picks a session handed back to taskman over one that needs you.

## 0.1.32 - 2026-10-25

- Only the session you're looking at can set your clipboard: a copy from a session in the background is dropped, with a warning to select it and copy again.
- taskman warns, naming the session, when a session asks to read your clipboard (it never passes a read on, nor answers it) or copies more than about 750 KB (over taskman's clipboard limit, so not copied). A session's copy keeps the selection it named, such as the primary one. Session titles are cleaned of characters that hide text (thanks, XdartMc).

## 0.1.31 - 2026-10-24

- When `gh` doesn't answer within 30 seconds (a keyring locked at login, say), a project keeps the GitHub panel it had, now and at the next start, and Settings says the answer is from before until `ctrl+a r` gets a new one. A project with no GitHub remote keeps saying so, rather than that gh didn't answer.
- Since 0.1.30, only taskman downloaded from a release updates itself. One built from source (`cargo build` and copied into `~/.local/bin`, say, or `cargo install --root ~/.local`), or installed by a package manager that builds it, only announces new releases, and `taskman uninstall` leaves it: update it the way it was installed, or switch to a release with the README's quick install. `taskman update` now says so in those words, rather than telling a package's user to `git pull` and rebuild.
- A command started with a signal ignored keeps ignoring it, as before 0.1.30: `nohup taskman update`, or `taskman status &` from a script, carries on when the terminal closes or `ctrl+c` is pressed, instead of ending.
- With a state folder shared between machines (a network folder), a second taskman on one machine no longer starts beside one running on the other, and says which machine that is; `taskman add` and `taskman close` there wait for the running one's reply rather than saying taskman isn't running.

## 0.1.30 - 2026-10-24

- On a project with a tracker, the Add form's Name hint says to set Type to Ticket for a ticket: a title typed while Type is Agent is the new agent's name, on Local files too.
- The install script's advice for putting taskman on your PATH now works for fish (`fish_add_path`) and for bash on macOS (`~/.bash_profile`, not `~/.bashrc`), so `taskman` is found in a new terminal.
- `ctrl+c` on a command such as `taskman status`, `taskman add` or `taskman update` now stops the `gh`, git and token commands it started, instead of leaving them running for up to their time limit; a SIGTERM or a closed terminal does the same. An interrupted `taskman update` no longer leaves the new binary's temporary copy beside the installed one. The command still ends as interrupted (exit status 130 for `ctrl+c`), so a script looping over commands stops. `taskman resume` leaves `ctrl+c` to the CLI it hands the terminal to, as before.
- A taskman you built from source is now a development build wherever its build folder is, so `taskman update` no longer replaces it, nor `taskman uninstall` removes it, when `CARGO_TARGET_DIR` names a folder other than `target`.
- When `taskman close` closes a ticket whose worktree is still being created, the footer keeps saying whether the worktree was removed or kept once git finishes, instead of that note being replaced at times by "Closed ENG-12".

## 0.1.29 - 2026-10-23

- taskman refuses a command it doesn't know (`taskman stauts`) with exit code 2 and says `taskman --help` lists them, instead of starting; `taskman help` is `taskman --help`.
- Started straight after it was killed (`kill -9`, out of memory) or crashed, taskman starts and says the last one didn't quit cleanly, instead of saying another taskman is already running; one that's still running is refused as before, even when the state folder's `lock` file was removed.
- With no terminal (`ssh host taskman` without `-t`), taskman says it needs one instead of "No such device or address", and a tickets.json that isn't text gets the same "move it aside" advice as other unreadable ones.
- When a tracker can't be reached, its panel says why in plain words (no network, a name that doesn't resolve, no answer within 20 seconds, a failure on the tracker's side) and that taskman tries again, instead of the HTTP library's error. A `gh` that doesn't answer within 30 seconds is no longer reported as logged out, and helpers still running when taskman quits (gh, git, a token command) are stopped with it.
- Idle, taskman wakes about 5 times a second instead of 20, and uses less processor time, which helps a laptop's battery: replies from its background work wake it as they come, rather than it checking for them ten times a second.
- Reading a session's history (`ctrl+a l`, `ctrl+a v`, scrolling back) no longer keeps it at the pane's full width afterwards: one read took a session with 10,000 rows from 21 to 51 MB for good, and now leaves it at 21 MB.
- An emoji widened by U+FE0F (⚠️ ❤️ ✔️) printed in a session's bottom-right cell no longer stops the session with "taskman stopped reading this session after an error" when the row above is printed to next.
- Quitting while taskman's own git is running (checking a worktree before removing it, say) no longer leaves an `index.lock` behind that makes your next commit there fail: git is asked to stop and cleans up, and its read-only checks take no lock at all.

## 0.1.28 - 2026-10-22

- A ticket's new comments are counted in plain words: `3 new comments` on its sidebar card, and on an agent's board by where they are, naming the tracker: `2 new Jira comments`, `1 new PR comment`, or `2 new Jira comments, 1 on the PR`. With the tracker panel's comments hidden, a line where they'd be says how many there are and that `ctrl+a c` shows them.
- `taskman status` now also strips variation selectors and zero-width characters, which can hide instructions in a title or comment, keeping the ones emoji need. A newline in a Local files file or column name no longer starts a line of its own in `taskman status` or `taskman move`.
- A session waiting on Claude Code's or Codex's question about trusting its folder now shows as needing you, in the sidebar, the waiting list and notifications, instead of idle. A Codex approval request in a session continued with `taskman resume` shows as needing you again, instead of working until the next hook.
- On Linux and WSL, taskman uses less processor time while a spinner shows or the selected session prints: it no longer polls the terminal over and over in the millisecond before each frame. Moving the mouse over taskman no longer redraws the screen.

## 0.1.27 - 2026-10-22

- The dialog that approves an agent from `taskman add --agent` keeps its keys on screen on small terminals: a long role scrolls with ↑/↓ and says how many lines are hidden. Every line of the role has a `│` bar in front, so none can pass for taskman's own text, and approving after the command stopped waiting no longer says it was added "while taskman was closed".
- `taskman add --new` run by a session no longer creates the ticket by itself: taskman shows you the title and description and creates the ticket only when you approve, so text a session read can't have it publish a secret as an issue. The command waits up to a minute and prints the new key, or says you declined. From your own shell, `--new` creates the ticket at once as before.
- In a short window, such as 80x24, the Settings and Add forms scroll to keep the field you're on in view, and their error and keys stay on screen: the Jira and Linear forms of a first run no longer type into fields you can't see. In a narrow one, each value and its hint go under the label instead of being squeezed beside it.
- An empty or relative `XDG_STATE_HOME` or `XDG_CONFIG_HOME` is ignored, as the XDG spec says, instead of putting taskman's folder in the current directory, where `taskman uninstall --purge` could then remove a folder of yours named `taskman`. `taskman uninstall --purge` also refuses a relative `TASKMAN_CONFIG`, and removes only full paths.
- Saving tickets.json or config.json through a link (stow, home-manager) writes the file the link leads to and keeps the link, and a save keeps the file's permissions: a config.json kept readable by you only stays that way.
- git, gh and token commands taskman runs can no longer reach its terminal. Before, ssh asking for a key's passphrase during a worktree's fetch printed its prompt over the screen again and again, took the keys you typed and used a full core until the time limit; now it fails at once, and the message says to add the key to ssh-agent with `ssh-add`.
- Selecting a ticket marks its new comments and reviews read, whatever panels show; they keep their `●` until you leave it, and `ctrl+a m` takes it off. The sidebar card says where they are (`2 new on issue`, `1 new on PR`), and a comment once read no longer comes back as new after a refresh.
- A session whose worktree was removed by hand, or whose project folder was moved, no longer starts in your home folder. Its pane and a toast say which folder is gone; Enter makes the worktree again on the ticket's branch, and `taskman resume` refuses too. A moved project folder no longer turns its PR panels off as "gh isn't installed".
- `taskman add` and `taskman close` no longer say "taskman isn't running" now and then while it is. They checked how old taskman's heartbeat file was by the wall clock, and a clock that steps forward, as WSL's does every half minute or so, made a running taskman look closed. They now check the lock taskman holds while it runs.

## 0.1.26 - 2026-10-21

- Settings → Help & feedback: each link's hint now lines up with the link above it, and the security link's label is just Security.
- Text fields in forms have a cursor: ←/→ move it, Home and End go to the ends, ctrl+←/→ (or alt+←/→) move a word, Delete deletes after it and ctrl+w the word before it, and typing and pasting go in where it is. Branch's presets are listed under it while it's focused, to pick with ↑/↓ and Enter, rather than cycled with ←/→.

## 0.1.25 - 2026-10-21

- Settings has a Help & feedback page: it opens the guide, the bug and feature forms, and a private security report on GitHub. The bug form comes filled in with the taskman, Claude Code or Codex versions, the OS and the terminal. Over SSH, or with no browser, it copies the link instead.

## 0.1.24 - 2026-10-20

- The sidebar no longer numbers its first nine cards, and `ctrl+a 1-9` no longer switches to them: the names get the room instead. Switch with `ctrl+a /` (jump to a card by name or key), `ctrl+a [` / `]` or a click.
- A Codex session whose automatic reviewer ("Approve for me" in `/permissions`) is deciding an approval now shows as working, with no bell or notification; only a prompt Codex puts to you shows "needs you", up to a second after Codex reports it.
- Updated rustls-webpki and webpki-roots for two certificate advisories (RUSTSEC-2026-0381, RUSTSEC-2026-0382), which could let a distrusted intermediate certificate be accepted on taskman's own connections to Jira, Linear and GitHub releases.

## 0.1.23 - 2026-10-20

- `taskman uninstall` removes taskman in one step: the program, and when you say so (`--purge`, or yes to its second question) your projects, accounts, saved state and the tokens taskman saved in your keychain or its token folder. It lists everything first, refuses while taskman runs, and leaves your repositories, worktrees and branches alone, listing the worktrees taskman made with the command to remove each.

## 0.1.22 - 2026-10-20

- A git, gh or token command that runs past its time limit now stops with everything it started (ssh, a credential helper) also where there's no `kill` program, as in slim container images. Before, what it started could keep running, and keep writing into a worktree taskman had already reported as failed.
- Scrolled back to the oldest row a session's pane still holds, once older rows have dropped off its history, the pane says which key opens the CLI's full transcript: `ctrl+o` in Claude Code, `ctrl+t` in Codex.
- taskman draws only when the screen changes: other sessions' output no longer redraws it, and an idle taskman draws once a second instead of ten times. With nine busy sessions in the background it takes about a third of the processor time it did.

## 0.1.21 - 2026-10-20

- Every dialog, form and settings page shows its keys the same way, each key in bold, and a row of keys too long for the screen breaks between keys instead of in the middle of one. The notices list on a small screen no longer cuts its keys off.
- Titles and names in Chinese, Japanese or Korean, or with emoji such as ⚠️, are cut to the columns they take on screen: they end with `…` at the edge of the sidebar, panels and forms instead of being clipped, the counts and providers in Settings stay in view, and `taskman status` keeps its columns in line.

## 0.1.20 - 2026-10-20

- For contributors: a pull request now notes its change in a file of its own under `changelog.d/` instead of a line under "Unreleased" in CHANGELOG.md, so pull requests no longer conflict there. `scripts/release.sh` moves the files into the version's section, in the order they were merged.
- The agents' board shows a ticket's latest review as the PR panel does: a dismissed review as dismissed rather than as a comment, and a comment with 💬. A PR or review state GitHub adds later shows by its own name rather than passing for open or for a comment.

## 0.1.19 - 2026-10-20

- In a session taskman started, `taskman status`, `taskman add` and `taskman move`, which sessions run without asking, now keep to the session's own project: another project's ticket, by its prefix or `--project`, is refused, so text a session read in one project can't have it read another project's tracker, or open sessions there, unasked. The error says how to go ahead: the same command with `env -u TASKMAN_REPO` in front, which Claude asks you about first. From your own shell, any project works as before.
- When a session starts needing you while you're away from taskman (the terminal says it lost the focus), taskman shows a desktop notification saying which ticket and why: the terminal's own (OSC 9) in iTerm2, WezTerm, Ghostty and kitty and over SSH, otherwise `osascript` or `terminal-notifier` on macOS, a Windows toast on WSL and `notify-send` on Linux. One per wait. Settings → General → Notify when you're away chooses the way or turns them off; inside tmux, turn on `focus-events` (see [Notifications](docs/guide.md#notifications)).
- A worktree taskman was creating when you quit, and git finished afterwards, is still taskman's: closing its ticket offers to remove it, as for any worktree taskman made. A worktree you made yourself in the ticket's folder, on its branch, is still never offered for removal.
- PR panels cost less again: a ticket's PR details (checks, reviews, comments and review threads) come in one GitHub query instead of two `gh` calls, and a ticket in the background fetches them only when the PR changed: a push, a comment or review, a new state, a conflict with its base appearing or going, or its checks passing or failing. With ten tickets in the background that's one `gh` process a minute instead of 21. The ticket on screen still fetches them on each refresh, and `ctrl+a r` too.

## 0.1.18 - 2026-10-20

- The list of recent footer messages moved from `ctrl+a L` to `ctrl+a ~` (tmux's key for its messages; `l` and `L` were easy to mix up) and is called notices: it opens with a line saying what it holds, and the ctrl+a menu, Help and the short-window pointer (`ctrl+a ~ lists it`) say so. The menu's `w` reads "waiting on you".
- `ctrl+a R` asks before restarting a session that's working or waiting on you, since the restart stops its turn part-way, or leaves its question unanswered; Enter restarts, Esc keeps it running. An idle or ended session restarts at once, as before.
- If taskman hits a bug while fetching a ticket or its PR, creating a worktree, testing a connection, listing issues or reading a token, it now says so in a red message pointing to `panics.log`, and the panel or session shows the error, instead of loading forever until you restart. `ctrl+a r` fetches again, and Enter retries the worktree.
- PR panels cost less: each refresh finds the PRs of all of a project's tickets with one GitHub query instead of one or two `gh` calls per ticket. With ten tickets in the background that's one `gh` process a minute instead of ten to twenty, each about 130 ms of CPU. The PR found and shown is the same.

## 0.1.17 - 2026-10-19

- Closing an overlay (help, the quit dialog, the links list) over an emoji such as ⚠️, or a session redrawing the text beside one, no longer leaves a stale character next to the emoji or moves the text after it a column right. Seen in tmux 3.4 and Windows Terminal; terminals that draw ⚠️ one column wide show it the same way.

## 0.1.16 - 2026-10-19

- `ctrl+a w` lists every session waiting on you, oldest first, with how long it has waited, why (permission or question) and what it asks for: for a permission prompt the tool and its command, as the Claude Code or Codex hook reports it. Enter goes to that session. A session that has waited a minute shows its time in the sidebar (`▲ 4m`) in place of "needs you". Sessions started by an older taskman show the prompt's message until their next prompt.
- Messages in the footer have a level. Errors (a worktree that couldn't be created, a file that couldn't be written, a session that didn't start) are red and stay until your next key, and a later message doesn't replace them; warnings are yellow and, like confirmations, clear after 4 seconds. The count of sessions waiting on you stays beside the message instead of being covered, and a long message wraps onto the blank row above the footer (or ends with `ctrl+a L lists it` on a short window).
- `ctrl+a L` lists the last 200 messages, newest first, with how long ago each came, so one that went by while you were typing into a session can be read again.
- A session that clears its history (`ESC[3J`, which `clear` sends in most shells) now loses it in the pane too, as in a terminal. If you're selecting text while it happens, the selection ends with a toast instead of copying the wrong rows.
- Making a session's pane shorter pushes its top rows into the history, and making it taller pulls them back, as in other terminals, rather than dropping rows at the bottom.
- A character that Unicode counts as three columns wide (U+17D8) no longer hides the text after it on its row; it shows as `�`, and selecting and copying still give the character.
- The terminal library, vt100, is now 0.18, with our changes on top of it.

## 0.1.15 - 2026-10-19

- Scrolling a session back over some emoji, such as ⚠️ (the warning sign with its emoji selector), no longer leaves stale characters on screen and pushes the pane's right edge a column out on those rows. taskman counted that emoji as one column where terminals such as Windows Terminal draw two, so everything after it on the row was drawn a column off and some of it was never redrawn.

## 0.1.14 - 2026-10-19

- Help (`ctrl+a ?`) wraps its lines instead of cutting them at 80 columns, so each key's description is whole (`ctrl+a {` / `}` ends with Enter), and lists the sidebar's badges in columns that no longer run together. It scrolls by its wrapped rows. The legend adds `✦`, which marks an agent; a card added by `taskman add` is now marked `+ new` rather than `✦ new`.
- The footer counts sessions waiting on you with `▲` when one of them asks you something, and leaves the count out rather than run it into the keys on a narrow window.
- Deleting a project counts its tickets and agents apart (`Its 4 tickets and 2 agents close too`), and the quit dialog says when quitting waits for a closed ticket's worktree to be removed.
- In a repository with no remote, the Add form's Base says the worktree starts from your local `HEAD` and names its branch, instead of `origin/main`.
- On an agent, `ctrl+a j`, `c` and `g` say what they change for tickets, or, in a project with no board to show, that agents have no panels, instead of silently flipping a setting; `p` and `m` say agents have no PR or comments instead of calling the agent a ticket.
- The project board no longer shows a ticket's branch twice when the project has no GitHub, and Project settings' Branch hint reads "Local files' own".
- The Welcome screen and the messages in a session's pane keep a margin, so wrapped lines don't run into the pane's edges.
- Where there's no keychain (WSL, a server), the account form's Keep in starts on File: paste the token and taskman writes it to a file only you can read, `~/.config/taskman/tokens/<account id>`, and saves only the command that reads it. No variable to set and no restart. Where there's a keychain, nothing changes. The guide also shows how to add a token variable to your startup file without the token showing on screen or in your shell history.
- A ticket session's startup instructions no longer ask for the key in the PR title, which taskman doesn't need: they ask for the PR from the ticket's branch, pushed under its own name, since the key in the branch is how taskman and the tracker link the PR. In the main checkout they still ask for the key in the branch's name.

## 0.1.13 - 2026-10-19

- `taskman add` adds a key unchecked when the account's token command isn't installed, as it does whenever the tracker can't be asked, instead of refusing it as not found. A tracker error that merely mentions "not found" (a name that didn't resolve, say) no longer reads as a missing ticket either, and Codex's sandbox hint follows the kind of failure rather than the HTTP library's wording.
- taskman starts without waiting for `gh` to say whether it's logged in, which took a second or more on some machines: the PR panel shows as it did last time, and changes if gh's answer has. A project taskman hasn't checked before shows its PR panel once gh answers. Projects on the same host ask gh once between them.
- Settings and the links list (`ctrl+a l`) scroll to keep the selected row in view, and say how many rows are hidden above and below. With more projects and accounts than fit, Settings could select a row below the bottom of the list, so the project `ctrl+d` would delete wasn't shown. The links list no longer shifts on every move while the selected link is in view.
- A session whose CLI exits keeps its last screen in the pane, with a bar saying how it ended (`Claude exited with code 1 · Enter to resume · ctrl+a x to close the ticket`), so what the CLI said before it went stays in view. A CLI that didn't start says so in its pane, and, when it isn't installed, what to do, instead of a toast cut off at the window's width. A session taskman stopped reading after an error says that and points to `panics.log`, which now names the session. An ended session you have seen and then left alone for the sleep time keeps only its last screen, freeing the memory its history took.
- Releases include Linux builds for arm64 (Graviton, Linux on Apple Silicon or Windows on ARM, Raspberry Pi with a 64-bit OS) and builds with musl for x86_64 and arm64, which run on Alpine and on distributions whose glibc is older than 2.34. The install script picks the right one; `taskman update` keeps an installed copy on its own build. A release is published only with every build, so the install script and `taskman update` never find one without the archive they want.
- Sessions' scrollback takes less of taskman's memory: rows are kept only up to their last character, so a busy session in an 80-column pane levels off at about 22 MB instead of 31 MB, and one in a 147-column pane at about 27 MB instead of 55 MB.
- Settings → General → **Scrollback** sets how many rows of history each session keeps, 1,000 to 50,000 (10,000, as before, by default). It applies to sessions started after the change.

## 0.1.12 - 2026-10-19

- taskman rewrites `inbox/alive` in its state folder once a second instead of about three times a second, so tools that watch the folder (backups, indexers, file watchers) are woken less. `taskman add` and `taskman close` still answer within a second.
- `taskman --help` and the bug report form name GitHub Issues among the trackers, and the install script, on a platform with no prebuilt release, links the guide's section on building from source.
- `taskman update --help` prints its usage instead of updating, and `taskman update` refuses arguments it doesn't know (such as a misspelt `--force`) instead of ignoring them. Every command now reads its options the same way: an empty `--project=` is refused with `--project needs a value`, and an option that takes no value refuses one (`taskman close --merged=no` was read as `--merged`).
- `taskman --help | head`, and the same with a command's usage or output, no longer ends in a "Broken pipe" panic when the reader stops early.
- A long paste into a session whose CLI reads slowly no longer freezes taskman until the CLI has read it all: keys, switching cards and quitting work meanwhile. Input that would leave more than 4 MB waiting for a session to read is dropped, and a toast says so.

## 0.1.11 - 2026-10-19

- `taskman --licenses` and the release archives' `LICENSE-THIRD-PARTY` list the crates without their versions.
- A click on a project's header, or a drag of it, makes it the current project: `ctrl+a n` and `ctrl+a ,` open on it until you select a card, instead of on the selected card's project. An empty project's header counts too, so the Add form can open on a project with no cards.
- taskman installs an update in the background only when `gh` verified its attestation, and only within the same minor version. Without `gh`, logged out, or with `TASKMAN_INSECURE_SKIP_ATTESTATION` set, the sidebar says `↑ vX.Y.Z: run taskman update` and Settings → Updates says why. A new minor version, such as 0.2.0, is a breaking release: the sidebar says `↑ v0.2.0: breaking changes`, Settings links its notes, and `taskman update` installs it. To go back to an earlier release, set Settings → Updates to "Only notify" and run the install script with `TASKMAN_VERSION=vX.Y.Z` (see the guide).
- The install script, `taskman update` and the background updates accept an attestation only from the release workflow run from a version tag or `main`, on a GitHub-hosted runner, and `taskman update` hands gh the archive in a new folder only you can open.
- `taskman status` no longer avoids the name of a session that was killed before it could say it ended, when it says what a session that isn't running would be called: like `taskman resume`, it counts a session as running while taskman or `taskman resume` runs it.
- The release binaries are about a fifth smaller, built with link-time optimisation. A release is now published only once CI has passed on its commit and each binary has run and reported the release's version, so a broken build no longer reaches the installs that update to it.

## 0.1.10 - 2026-10-18

- Typing in the Add form (`ctrl+a n`) while it's on Type, or on another choice, now goes to the Ticket or Name field instead of being dropped: a number, a key of the project or a link switches Type to Ticket, so `ctrl+a n` then `52` adds ENG-52, and anything else names an agent. A paste lands there too.
- Branch names are treated as others' text, like titles and comments. A session's brief names a branch only when it is plain (letters, digits, `.`, `_`, `/`, `-`) and otherwise says to run `taskman status` for it; the sidebar, the panels and `taskman status` clean branch names of characters that hide text. A Local files ticket's branch is now made from its key and the rest of its file name as a slug, rather than taken from the file name as it is. A ticket no longer takes the branch of a PR from a fork as its own. Branches tickets already have are kept.
- taskman asks the terminal for its background when it starts, and on a light one draws the selected card, the footer, hints and toasts so they read (they were dark grey bars and yellow text on white), and tells sessions the real colours, so Claude Code and Codex pick their light themes. Without an answer it reads `COLORFGBG`, else draws as before. Settings → General → **Theme** sets light or dark instead.
- After a project is renamed, `taskman add --agent`, `taskman close --agent`, the Add form and the agent dialog find the agents added before the rename, by name: `taskman close --agent` said they weren't open, and `taskman add --agent` asked for a second agent of the same name.
- Narrowing the window no longer ends a session that has a wide character (CJK text or an emoji such as ✅) at the end of a line: the session's CLI was killed when that line was next erased or written over.

## 0.1.9 - 2026-10-18

- Running an older taskman no longer drops settings and state a newer one saved, such as `"sleep_after": null` (never sleep): fields it doesn't know in `tickets.json` and `config.json` are kept when it saves. Both files now carry a `"format"` number, and a taskman refuses a file of a newer format, leaving it as it is, instead of misreading it. Older releases still drop fields they don't know.
- A key typed after the terminal is resized now arrives at once. It used to wait for the next key (the Enter that sends a prompt, the `y` that answers a permission prompt), with taskman using most of a processor core meanwhile.
- In a project with a tracker, a project agent now hands work that changes code or files to a ticket session: it creates a ticket, adds it with `taskman add` and briefs its session, unless you ask it to make the change itself or its role says it may. It creates the ticket with `taskman add --new`, which now works on every tracker.
- `taskman add --new "Title"` creates the ticket in Linear, Jira and GitHub Issues too, with the project's account, then adds it: in Linear's team or Jira's project the ticket prefix names (Jira: as a Task; a project that requires other fields is refused with Jira's reasons), or in the project's GitHub repository. `--description TEXT` gives it a description, on Local files too. A create that may have reached the tracker but failed says the ticket may exist, so look before running it again.
- A worktree whose `git worktree add` was stopped partway (it ran past the 5-minute limit, or was killed) is removed and made again instead of used: it had every file staged for deletion, which a session's next commit could delete. With worktrees inside the repository, the `.git/info/exclude` line is now appended, so the file's other rules stay even when it isn't UTF-8.

## 0.1.8 - 2026-10-18

- The faint line between a project's agents and its tickets in the sidebar is gone: agents and tickets are spaced like any other cards again.

## 0.1.7 - 2026-10-18

- Reorder the sidebar. `ctrl+a }` and `ctrl+a {` move the selected agent or ticket down or up one place and start move mode, where `{`/`}` or ↑/↓ go on, `p` moves its project instead (every project shows folded meanwhile), Enter keeps the order and Esc puts it back. Or drag a card, or a project's header, with the mouse: a line shows where it would land, the sidebar scrolls at its edges, release drops and Esc cancels. A card stays among its project's agents or tickets, and the order is saved in the order the lists already had, so `ctrl+a 1-9` follow it. A project with both agents and tickets now shows a faint line between them. A click on a project's header folds it when the button comes up, not when it goes down.

## 0.1.6 - 2026-10-18

- The Add form (`ctrl+a n`) now opens on Type, set to Agent, so ←/→ switches to Ticket right away. The open issues are still fetched when it opens, ready under the Ticket field.
- `ctrl+a /` jumps to a ticket, agent or project by typing: the sidebar narrows to the cards whose key (or number), title, agent name or project name contain what you type, ↑/↓ move among them, Enter selects one and Esc leaves the selection as it was.
- A ticket's title in the sidebar is cleaned of control characters, as the panels' already were.

## 0.1.5 - 2026-10-15

- A session that won't resume because Claude Code runs its conversation as a background session (`claude --bg`) now keeps Claude's message on screen instead of flashing it, and Enter stops that copy with `claude stop` and resumes it in the pane. If the stop fails, the pane says so and gives the command to run yourself.

## 0.1.4 - 2026-10-15

- Double-click a word to select and copy it (a key, path, URL or id), or triple-click a line, in any pane. It behaves like a dragged selection: it stays until a click, a key or Esc, and `ctrl+c` copies it again.
- Sessions you haven't looked at for an hour now go to sleep to free their memory (a Claude Code session with its servers is a few hundred MB, and many open tickets could exhaust a small machine, WSL's by default). A sleeping session shows `☾` in the sidebar and wakes, on the same conversation, when you select it. Only idle sessions and ones waiting on your turn sleep, never the one in front, a project agent, one that's working or needs you, or one with a background task running (a dev server, a watcher). Settings → General sets the time (15 minutes to never) and an optional limit on how many sessions stay awake. `taskman status` says a session is asleep, since it can't be messaged until you select it.

## 0.1.3 - 2026-10-14

- Updated rustls, the TLS library taskman uses for HTTPS, to 0.23.46 for its security advisories (RUSTSEC-2026-0346 to 0349).

## 0.1.2 - 2026-10-12

- The account form shows the page that makes a token as its full address, on a line of its own, so terminals that don't open links can still open or copy it. Linear's now includes the workspace typed, which the page needs.
- A token variable that isn't set now names `~/.bash_profile` for bash on macOS, the file Terminal's bash reads, instead of `~/.bashrc`. The guide says how to find your shell's startup file.

## 0.1.1 - 2026-10-12

- Arrow keys now leave a form's list: in the Add form's open issues (and the project form's projects or teams), ↑ on the first entry goes back to what's typed and on up through the fields, instead of stopping there. The Add form's Ticket field and its list now come last, below CLI, Worktree and Base, so a long list never stands between you and the other fields; the form still opens on Ticket.
- Adding a project with Jira or Linear is one form that signs in first: enter the site or workspace, then a new account's email and token right there (no second form, no repeated provider or site), and taskman lists the Jira projects or Linear teams the account can see to pick the ticket prefix from. A saved account that fits is picked for you; a key can still be typed when the list can't load. A project's settings work the same way. GitHub Issues and Local files suggest a prefix, a board's from the ticket files it has.
- The account form can save a Jira or Linear token to your keychain in one step: on macOS and on Linux with a desktop keyring, paste it into the form and taskman keeps it in the macOS Keychain or Secret Service, saving only `keychain:jira-1`. Deleting the account offers to delete the token there too.
- Clearer first-run token setup: the account form no longer starts with `env:JIRA_API_TOKEN` filled in, links the page that makes a token, and says taskman never saves the token in its files. A variable that isn't set says what to add to which file, and a token command that fails points to the guide.

## 0.1.0 - 2026-10-12

- First public release. taskman is a terminal UI for working on several tickets at once: each ticket gets the real `claude` or `codex` CLI in its own git worktree, with its Jira, Linear, GitHub Issues or Local files issue and its GitHub PR beside it.
- The sidebar shows which session needs you, and project agents coordinate the tickets by messaging their sessions. Sessions read their ticket and PR with `taskman status`; `taskman add` and `taskman close` work from any shell.
- Prebuilt binaries for macOS (Apple Silicon and Intel) and Linux x86_64, an install script that checks the release's `SHA256SUMS` and, with the GitHub CLI, its build attestation, and updates in the background with the same checks.
