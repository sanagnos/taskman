# clone_import.qnt: importing a sandboxed session's work, and closing its clone

A formal model of how taskman brings a sandboxed session's commits from its clone into the user's repository, and how it closes the clone, written in [Quint](https://github.com/quint-co/quint) and checked with TLC (`quint verify --backend tlc`), which tries every order of events the model allows within its bounds. It was written from the design of sandboxed sessions, not from the code: the rules below say what taskman may change in the user's repository (*refs*), how a session's work is imported (*imports*), and how its clone is closed (*the close*). It comes before the code that imports and closes. Neither `cargo build` nor `cargo test` needs Quint. It's TLC rather than Quint's default back end, which checks only up to a number of steps and asks a question on the terminal before checking a liveness property.

## What it models

Three parts, kept apart:

- **The world.** The session's CLI: it commits on the clone's branch, leaves files uncommitted, and writes the outbox's Stop counter with any value (one more, forged, lower, reset, or the same again). The user: closes the ticket, asks for a refresh, moves the ticket branch (which makes it theirs), retries or forgets a failed close, opens the session again. taskman crashing at any step, and starting again.
- **taskman's side,** split at each durable write and at each read whose result a later step uses:
  - what's on disk (`disk`), which a crash keeps: the record's stage (Ready, Closing, Kept, Removed, Forgotten), the refs `import`, `set` and the ticket branch, the commits in the user's repository, the byte counter and an import's reservation, the wanted generation `g`, the published outcome `{g, outcome, commit}`, the clone's branch tip, whether it has files not committed, and the outbox's counter;
  - what's in memory (`mem`), which a crash loses: the counter as last seen, whether it runs the session, the owner lock and the record lock, the imports under way, and a failed close waiting for the user.
  - The TUI's thread observes turn ends (a change in the counter's value, or a silent stop), raising `g` durably; its poll, level-triggered, starts an import while the wanted `g` is above the published one and none is under way for it; the UI writes Closing with no lock, and stops and reaps the session.
  - The worker's import: take the record lock (an error ends it, it isn't contention), settle a reservation a crash left, re-read the record, fetch the tip (which can fail, publishing `none`), reserve the bytes, move the objects in, set the counter to the reservation's total and remove the reservation, re-read, set `import`, re-read, follow (branch and `set` in one transaction with old values, so a branch the user moved is left: outcome `kept`), publish only if `g` is above the published one, unlock.
  - The close's worker: the owner lock, then the record lock, re-read (Closing), begin a fresh `g_close` above every wanted `g`, the same import for it, go on only with `g_close`'s own published outcome (else it stays Closing and waits for retry or forget), the removal check (commits not in `import`, or files not committed; it can fail to tell, which keeps the clone), then removal or Kept.
- **An account of what happened** (`acct`, `broke`), which taskman's rules never read: the highest `g` an observed turn end is owed, the highest `g` ever published, the close's `g_close` and whether it was begun with the record Closing and the session gone, and notes made as a ref moves, an outcome is published or the clone is removed, judged by the state as it really is then.

**The reservation.** Before moving objects in, the import writes a reservation beside the byte counter, durably: the bytes, the commit they bring (`tip` here), each file it will move in with its size, and the counter's total once they're in. Before it reads the counter, the record lock's next holder settles a reservation that's still there, as one is only after a crash: the counter is set to the total if the commit is in the repository (or that can't be told), and to the total less the bytes if it isn't, then the reservation is removed. Each is a value written, not an amount added, so a crash during a settle and the settle done again come to the same. The model moves the objects in at once. In the code a crash can leave some files in and not others; with the commit not yet whole, the counter is set to the total less the sizes of the files not in, so only those that got in are counted. Settling by the commit, not the files, keeps the count when the user's git has repacked the objects since.

Commits are sets of commit ids (a commit and its history), so "in `import`" is a subset test, and a fork is representable.

**Bounds.** 2 turn ends and 2 commits, 1 refresh, 1 close, 1 user move of the branch, 1 fault (a lock error, a failed fetch, or a removal check that can't tell), and 1 crash, allowed at every step. Two imports may be under way at once besides the close's (`SLOTS = 2`), so an older one can finish after a newer one. The small model, for liveness, has one.

**The close as shipped.** The model's close removes the clone once `g_close`'s outcome is published and the removal check passes, and keeps it otherwise. The close taskman ships always keeps the clone, closed off, and never removes it. Each of its runs is a run of the model in which the removal is never taken, so every safety property below holds for it a fortiori; `removalEarned` and `workKept` hold trivially, as nothing is removed. For `closeFinishes`, the shipped close takes Kept where the model chooses between removal and Kept, a step the model also allows, so a close still ends; that's argued, not a separate run.

## Properties

| Rule | Property | In words | Kind |
|---|---|---|---|
| Refs | `refsOwned` | No ref moves with the record past Closing (Kept, Removed, Forgotten), nor by a refresh once the close holds the record lock and has begun `g_close`. The close's import moves refs only while Closing. | invariant |
| Refs | `usersBranchStays` | taskman never moves a branch the user moved. | invariant |
| Refs | `refsStopAtClosing` | No refresh moves a ref once the record is Closing. **The design doesn't hold this** (below). | invariant |
| Imports | `publishedRises` | The published `g` never goes down. | invariant |
| Imports | `turnEndsKept` | The wanted `g` is never below the `g` an observed turn end raised: a crash doesn't lose it, and every change of the counter's value is a turn end. | invariant |
| Imports | `importHoldsTip` | A `fetched` or `kept` outcome for `g` holds a tip fetched after `g` was raised. | invariant |
| Imports | `chargedCoversDisk` | No commit is in the user's repository without its bytes counted or reserved first. | invariant |
| Imports | `chargeMatchesDisk` | With no reservation on disk, the byte counter matches the disk, whatever step a crash came at. | invariant |
| The close | `removalEarned` | Removal only after `g_close`'s own published outcome, `g_close` begun with the record Closing and the session gone. | invariant |
| The close | `workKept` | Unique work (a commit not in `import`, a file not committed) is never removed. | invariant |
| Imports | `wantedPublished` | Every wanted `g` is published while the record is Ready (past Ready, `g_close` is above it). | liveness |
| Imports | `turnsPublished` | Every observed turn end leads to an outcome published for a `g` at or above it. | liveness |
| The close | `closeFinishes` | A close ends: removed, kept, or waiting for the user's retry or forget. | liveness |

`wantedPublished` and `turnsPublished` are said as "again and again, the published `g` catches up with the wanted one (or the owed one)": every raise of `g` is bounded here, so after the last one that says each is published in the end, and it's one property for the checker rather than one for each `g` (which took far longer). The liveness properties assume taskman's own steps happen while they can (the poll, the worker's steps, the locks strongly, a start after a crash) and nothing of the user or the session. Faults and crashes are bounded, so they can't recur for ever.

**Each property is seen to fail.** `clone_import_test.qnt` has the spec once for each rule broken on purpose (`bugs` in clone_import.qnt), and `clone_import_check.sh --all` checks that each fails its property:

| Broken rule | Fails |
|---|---|
| `acceptAny`: the close goes on with whatever outcome is published | `removalEarned` |
| `noGCheck`: publish without checking `g` is above the published one | `publishedRises` |
| `noReread`: no re-read of the record after the lock or before a ref move | `refsOwned` |
| `edgeCounter`: a turn end only when the counter goes up | `turnEndsKept` |
| `crashLosesWanted`: the wanted `g` isn't saved | `turnEndsKept`, and `turnsPublished` in the small model |
| `noCheck`: removal without the removal check | `workKept` |
| `followBlind`: the follow without the old values | `usersBranchStays` |
| `lateG`: publish under the `g` wanted at the end, not the one begun for | `importHoldsTip` |
| `smallPollOnce`: the poll starts an import once per `g`, not again after one ended unpublished | `wantedPublished` |
| `noSettle`: the lock's next holder reserves over a reservation a crash left, unsettled | `chargeMatchesDisk` |
| `addOnSettle`: settling adds the reservation's bytes to the counter, not sets it to the total | `chargeMatchesDisk` |

The spec also declares observations, states that must be reachable or a property about them holds idly: a removal after imported work, a clone kept for files not committed, the `kept` outcome, a refresh's outcome published as the close begins, an older import's publish refused, a removal after a crash, a turn end by a lower counter, and a crash that leaves a reservation with its objects in, and one with them not in.

## What the design doesn't hold

Each of these is a counterexample the checker finds in the design as the spec states it. `clone_import_check.sh` checks that each still fails, so a change to the design that fixes one shows up.

**1. A refresh's ref can move after the record is Closing (`refsStopAtClosing`).** The UI writes Closing with no lock (the close's first step), and a refresh re-reads the record before each ref transaction (the imports' rule). The re-read and the transaction are two steps, so Closing can come between them. The trace: a silent stop; the poll starts an import; it takes the record lock, re-reads (Ready), the session commits, it fetches, reserves, moves the objects in, re-reads before `import` (Ready); the UI writes Closing; the import sets `import`. The follow can move the branch after Closing the same way. What does hold (`refsOwned`): no ref moves once the close holds the record lock and has begun `g_close`, nor once the record is Kept, Removed or Forgotten, because the refresh holds the record lock from its re-read to its unlock and the close takes that lock before `g_close`. The close's rule isn't touched: the close's import comes after, under the lock, and is the one that counts. So this breaks an earlier wording of the refs rule ("no ref moves after Closing, except by the close's own import"), not the rule as it stands, whose test is a fetch *waiting* for the lock. No lock taken by the UI could close it without the UI waiting on the worker. The fix is in the wording: "no ref moves after the close's worker holds the record lock, except by its own import", and the guide shouldn't promise that nothing moves once a close is asked for.

**2. A session that outlives taskman's crash can lose work at the close (`orphans`, `workKept`).** The close relies on step 2, the session stopped and reaped, and the owner lock is taskman's, not the CLI's (docs/architecture.md). After a crash, the restart picks up the Closing record (the close's rule) with the owner lock free and no CLI to reap, as far as it knows. If the CLI outlived the crash (it ignored the hangup, as a stopped CLI may), it goes on writing the clone. The trace: the UI writes Closing; taskman crashes before the reap; it starts again; the close takes both locks, begins `g_close`, imports, finds the clone clean; the orphaned CLI commits; the clone is removed with that commit. `removalEarned` fails with it, as `g_close` wasn't begun with the session gone. Nothing in the rules on what a session reaches or on the close says the session's jail ends with taskman. The design holds only if it does: the session's bwrap needs `--die-with-parent` (it has a PID namespace of its own, so the whole jail goes with it), and a test: taskman killed with SIGKILL mid-session, and the CLI gone before the restart. The model's `ok` assumes that (`ORPHANS = false`). The same orphan would also run beside a new session the restart starts on a Ready clone, which the rule of one copy of a session forbids, outside this model.

**Unspecified, taken one way here.** Forget isn't said to wait for the record lock. The model has it wait, as a removal would. Without that (`forgetUnlocked`), an import that re-read Ready before the close can still move `import` or the branch after the user forgot the record: the close's lock failed with an error (not contention), so the close waits for the user; the user forgot; and the import, still holding the record lock, sets `import`. That breaks `refsOwned`. So forget must take the record lock, or be done by the worker, which takes it.

## What it leaves out

- **Several taskman processes on one record.** One TUI and its worker only; a crash and restart stand for the rest. The record lock would serialise a second process's imports as it does the poll's two.
- **Two writers of `g`.** The TUI raises `g` on its thread and the close's worker raises it on its own, with no lock in common. Here each raise is one step, so no update is lost. In the code each must be a read and write of the file under a lock both take, or a raise from a stale copy in memory could write a `g` below `g_close`, and a later close could take an earlier attempt's outcome for its own.
- **The `fetching` and `interrupted` outcomes.** Here an import that a crash cut short leaves the wanted `g` above the published one, and the poll starts it again. The spec's `interrupted` (`fetching` with its process gone) is that state shown to the user; if the code publishes `fetching` for `g` before the import ends, its final outcome for the same `g` isn't "above" it, and the g check must allow it.
- **The folder's identity, and its removal by descriptors.** The record's owner and identity are taken to stay the record's while it's Ready or Closing; replacing the folder is the folder tests' (an inode on another device, a swapped folder).
- **git itself.** A ref transaction is one step that either happens or doesn't; a crash ends taskman's git with it (`PR_SET_PDEATHSIG`); `git gc` doesn't prune objects moved in before `import` names them; the fetch's quarantine, limits and bounded output are the fetch's own tests'.
- **The session resetting its branch.** The tip only grows by commits; a fork is representable but not made.
- **Session starts while the record is Closing,** and a second CLI on a clone: the UI thread writes Closing and starts sessions, so they're ordered; the owner lock keeps a session to one copy.
- **The removal and its Removed record** are one step; a crash between them is the code's recovery (`clone::recover`).
- **Release by hand** of a Kept or orphaned record, and new records for the same ticket after the close.

## Size

**Last checked** 2026-12-16, `clone_import_check.sh --all` on 8 arm64 cores with `SPECS_HEAP=24G`, in 1 hour 30 minutes of checking: all good. The safety invariants hold over 27,031,069 states, and each liveness property over 8,190,214 in the small model; every observation is reached; the two known counterexamples, `forgetUnlocked` and each broken rule fail their property, as they should.

Checked with Quint 0.34.0 and TLC; the times are that check's. The script's default heap is 5 GB.

| Run | States | Time |
|---|---|---|
| `ok`, the safety invariants (two imports at once, a crash) | 27.0 million | 7 minutes |
| each observation | stops at the first state reaching it | under 2 minutes each |
| `small`, `wantedPublished` | 8.2 million | 15 minutes |
| `small`, `turnsPublished` | 8.2 million | 15 minutes |
| `small`, `closeFinishes` | 8.2 million | 36 minutes |
| each counterexample and broken rule | stops at the first violation | under 2 minutes each |

Two liveness properties at once ran far slower than one (a run of `turnsPublished` and `closeFinishes` together was stopped after 20 minutes, still exploring), so each has a run of its own. A second crash, or three turns, wasn't tried within the time box: the full model grows several times over with each. That's residual risk, covered by the fetch's and the import's tests that kill the worker at each durable write.

## Running it

The design (safety, observations, liveness, and the known counterexamples) takes about 2 hours on 8 cores; `--all` also checks that each broken rule fails its property:

```bash
specs/clone_import_check.sh
specs/clone_import_check.sh --all
```

It needs Quint 0.34.0 and Java 21 or newer on `PATH`. Quint's release page has a binary for each system (`quint-linux-amd64` and so on) that needs nothing else installed; on first use it downloads its evaluator and the model checker into `~/.quint` (`QUINT_HOME` moves that). Runs go one at a time, with up to `SPECS_HEAP` of memory (5G unless set), beside Apalache's server, which Quint starts with 4 GB; the checker's working files go under `SPECS_TMP`, else `/dev/shm`, and are removed at the end. So a machine with 16 GB does: 5 GB of heap, 4 GB for the server, and the rest for the system and, unless `SPECS_TMP` names a folder on disk, the working files in `/dev/shm`, which is memory. A bigger heap goes faster: `--all` took 1 hour 18 minutes with `SPECS_HEAP=24G` on 8 cores and 64 GB (the last check, above).

To look at one case:

```bash
quint run --main ok --max-samples 1000 specs/clone_import_test.qnt
quint verify --backend tlc --main noReread --invariant refsOwned specs/clone_import_test.qnt </dev/null
```
