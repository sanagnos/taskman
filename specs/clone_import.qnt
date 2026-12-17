// -*- mode: Bluespec; -*-
// How taskman imports a sandboxed session's work from its clone and closes the clone: the
// generations (wanted and published), the record lock and the owner lock, the worker's import
// split at each durable write, the close with its own fresh generation, and a crash at any step.
// It models the world (the session, the user, crashes) and taskman's rules, not taskman's data.
// See clone_import.md for what is left out and how it's checked.

/// The rules broken on purpose, one at a time (`BUG`), so that each property is seen to fail.
module bugs {
  type Bug =
    | NoBug
    | AcceptAny        // the close goes on with whatever outcome is published, not its own g_close's
    | NoGCheck         // an import publishes without checking its g is above the published one
    | NoReread         // the import never re-reads the record: not after the lock, not before a ref move
    | EdgeCounter      // a turn end is seen only when the Stop counter goes up
    | CrashLosesWanted // the wanted g isn't saved: a crash takes it back to the published one
    | NoCheck          // the close removes the clone without the removal check
    | FollowBlind      // the follow moves the branch without checking it's still taskman's (`set`)
    | LateG            // an import publishes under the g wanted at its end, not the one it began for
    | PollOnce         // the poll starts an import once for each g, and not again if it ends unpublished
    | NoSettle         // the lock's next holder reserves over a reservation a crash left, unsettled
    | AddOnSettle      // the counter has the reservation's bytes added, not set to the total it names
    // Not a rule broken but a reading of the spec, which doesn't say: forget doesn't wait for the
    // record lock.
    | ForgetUnlocked
}

module clone_import {
  import bugs.*
  const BUG: Bug
  /// How many imports may be under way at once besides the close's: 2 lets an older one finish
  /// after a newer one, which the g check is for; 1 is the small model, for liveness.
  const SLOTS: int
  /// How many times taskman may crash in a run.
  const CRASHES: int
  /// How many turn ends the session has (counter writes and silent stops), and commits it makes.
  const TURNS: int
  /// Whether a session's CLI may outlive taskman's crash. The design needs it not to (the
  /// session's jail ends with taskman); `true` shows what follows when it doesn't.
  const ORPHANS: bool

  // ---- the parts ----

  type Stage =
    | Ready     // the session works in the clone
    | Closing   // the ticket is closing: the final import, the check, then Removed or Kept
    | Kept      // the clone stays, with work not imported, or a check that couldn't tell
    | Removed   // the clone is gone, its work imported
    | Forgotten // the user gave the close up, having been told what would be lost

  /// What an import published: fetched (and the branch followed), kept (the branch is the
  /// user's, the commits are at `import`), or none (it failed, with why).
  type Out = Fetched | UserBranch | NoOutcome

  /// A commit is the set of the commits in its history, itself included: 0 is where the branch
  /// was made, 1 and 2 the session's, 3 the user's. So "a is in b's history" is `a.subseteq(b)`.
  pure val Base: Set[int] = Set(0)
  pure val UserCommit = 3

  type Pub = { g: int, out: Out, commit: Set[int], byClose: bool }

  /// An import's reservation, a file of the record's beside the counter: the bytes its objects
  /// take, the objects (`tip` stands for the commit it names) and the counter's total once they
  /// are in. Settled, it sets the counter to the total if the objects are in, or below it by the
  /// bytes if not: a value either way, so settling twice comes to the same.
  type Resv = { on: bool, bytes: int, tip: Set[int], total: int }
  pure val noResv: Resv = { on: false, bytes: 0, tip: Base, total: 0 }

  /// The imports under way: R1 and R2 for the poll's, CW for the close's.
  type Slot = R1 | R2 | CW
  pure val Refreshers: Set[Slot] = if (SLOTS >= 2) Set(R1, R2) else Set(R1)
  pure val Slots: Set[Slot] = Refreshers.union(Set(CW))

  type Phase =
    | Idle
    | WantOwner // the close: waiting for the owner lock
    | Waiting   // waiting for the record lock
    | Settle    // holds the record lock: settles a reservation left by a crash, setting the counter
    | Cleared   // and then removes the reservation
    | Read      // re-reads the record and its stage
    | Raise     // the close: begins its own generation, g_close
    | Fetch     // fetches the clone's branch tip into a quarantine
    | Reserve   // names its reservation, durably: the bytes, the objects, the counter's total
    | Promote   // moves the objects in, durably
    | Count     // sets the counter to the reservation's total
    | Unreserve // removes the reservation
    | Reread1   // re-reads the record before setting `import`
    | SetImport // the transaction on `import`
    | Reread2   // re-reads the record before following
    | Follow    // the transaction on the branch and `set`, if the branch is still taskman's
    | Publish   // publishes {g, outcome} if g is above the published one
    | Unlock
    | Decide    // the close: goes on only with g_close's own outcome
    | Check     // the close: the removal check
    | Remove    // the close: removes the clone

  type Worker = {
    phase: Phase,
    g: int,           // the generation it imports for
    tip: Set[int],    // the tip it fetched
    ok: bool,         // what its last re-read found
    out: Out,
    at: int,          // the wanted g when it fetched: its fetch began after every g up to it
  }
  pure val idle: Worker = { phase: Idle, g: 0, tip: Base, ok: false, out: NoOutcome, at: 0 }

  type Holder = Nobody | By(Slot)
  type OwnerHolder = Free | Session | Closer

  /// What's on disk: the record, the user's refs and objects, the generations, and the clone and
  /// outbox the session writes. A crash keeps all of it.
  var disk: {
    stage: Stage,
    imp: Set[int], set: Set[int], branch: Set[int],
    objs: Set[int],  // the commits in the user's repository
    charged: int,    // the byte counter: one per commit
    resv: Resv,      // the reservation, if there is one
    wanted: int,     // taskman's g, raised on each turn end it observes, a refresh and the close
    pub: Pub,
    tip: Set[int],   // the clone's branch
    dirty: bool,     // the clone has changed, staged or untracked files
    counter: int,    // the outbox's Stop counter
  }
  /// What taskman holds in memory, and the locks it holds: a crash loses all of it.
  type Mem = {
    up: bool,
    lastSeen: int,       // the Stop counter as it last saw it
    known: bool,         // it runs the session, and will reap it
    owner: OwnerHolder,  // the owner lock
    lock: Holder,        // the record lock
    ws: Slot -> Worker,
    failed: bool,        // the close failed, and waits for the user's retry or forget
    launched: int,       // only with PollOnce: the highest g it started an import for
  }
  var mem: Mem
  /// Whether the session's CLI runs.
  var alive: bool
  /// What the world has left to do, so the runs are finite.
  var budget: {
    turns: int, commits: int, refresh: int, close: int, crash: int, fault: int, move: int,
  }
  /// An account of what happened, which taskman's rules never read.
  var acct: {
    owed: int,      // the highest g an observed turn end must be imported under
    peak: int,      // the highest g ever published
    gc: int,        // the close's g_close, once it has one (else -1)
    gcFresh: bool,  // g_close was begun with the record Closing and the session gone
    closing: bool,  // the close holds the record lock and has begun g_close
  }
  /// What went wrong, noted as it happens: these stay false unless a rule is broken.
  type Broke = {
    afterClosing: bool, // a refresh moved a ref with the record Closing
    unowned: bool,      // a ref moved with the record past Closing, or under the close's lock
    usersBranch: bool,  // taskman moved a branch the user had moved
    staleTip: bool,     // an outcome was published for a g raised after its fetch began
    removedEarly: bool, // removed without g_close's own outcome, begun after Closing
    workLost: bool,     // removed with commits not imported or files not committed
  }
  var broke: Broke
  val vars = (disk, mem, alive, budget, acct, broke)

  // ---- helpers ----

  pure def maybe(b: bool): Set[bool] = if (b) Set(false, true) else Set(false)
  val faults: Set[bool] = maybe(budget.fault > 0)
  def spent(err: bool): int = if (err) budget.fault - 1 else budget.fault
  def w(s: Slot): Worker = mem.ws.get(s)
  pure def kind(s: Slot): bool = s == CW // true for the close
  /// What a re-read must find for the import to go on.
  def stillOurs(s: Slot): bool = if (s == CW) disk.stage == Closing else disk.stage == Ready
  def reread(s: Slot): bool = BUG == NoReread or stillOurs(s)
  val unique: bool = not(disk.tip.subseteq(disk.imp)) or disk.dirty

  /// Worker `s` goes on to `x`, and nothing else changes.
  action move(s: Slot, x: Worker): bool = all {
    mem' = { ...mem, ws: mem.ws.set(s, x) },
    disk' = disk, alive' = alive, budget' = budget, acct' = acct, broke' = broke,
  }
  /// The close lets go of both locks and stops; `failed` when it waits for the user.
  pure def closeEnds(m: Mem, failed: bool): Mem =
    {
      ...m, ws: m.ws.set(CW, idle), owner: if (m.owner == Closer) Free else m.owner,
      lock: if (m.lock == By(CW)) Nobody else m.lock, failed: failed,
    }

  /// Notes on a ref moved by worker `s`, judged by the record as it is now.
  def refMoved(s: Slot): Broke = {
    ...broke,
    afterClosing: broke.afterClosing or (s != CW and disk.stage == Closing),
    unowned: broke.unowned or or {
      disk.stage == Kept, disk.stage == Removed, disk.stage == Forgotten,
      s != CW and acct.closing,
      s == CW and disk.stage != Closing,
    },
  }

  // ---- taskman: the TUI's thread ----

  /// The TUI reads the outbox: any change in the counter is a turn end, which raises g.
  action observe: bool = {
    val seen = if (BUG == EdgeCounter) disk.counter > mem.lastSeen else true
    all {
      mem.up, disk.stage == Ready or disk.stage == Closing, disk.counter != mem.lastSeen,
      disk' = if (seen) { ...disk, wanted: disk.wanted + 1 } else disk,
      mem' = { ...mem, lastSeen: disk.counter },
      // Observed: an import for g at or above it is owed, whatever taskman does about it.
      acct' = { ...acct, owed: disk.wanted + 1 },
      alive' = alive, budget' = budget, broke' = broke,
    }
  }

  /// SILENT_STOP or Claude's "Interrupted" line: a turn end with no Stop.
  action silentStop: bool = all {
    mem.up, mem.known, alive, disk.stage == Ready, budget.turns > 0,
    disk' = { ...disk, wanted: disk.wanted + 1 },
    acct' = { ...acct, owed: disk.wanted + 1 },
    budget' = { ...budget, turns: budget.turns - 1 },
    mem' = mem, alive' = alive, broke' = broke,
  }

  /// The poll, level-triggered: while the wanted g is above the published one and no import is
  /// under way for it, it starts one.
  action poll(s: Slot): bool = all {
    mem.up, disk.stage == Ready, s != CW, w(s).phase == Idle,
    disk.wanted > disk.pub.g,
    Refreshers.forall(o => w(o).phase == Idle or w(o).g < disk.wanted),
    BUG != PollOnce or disk.wanted > mem.launched,
    mem' = {
      ...mem, ws: mem.ws.set(s, { ...idle, phase: Waiting, g: disk.wanted }),
      launched: if (BUG == PollOnce) disk.wanted else mem.launched,
    },
    disk' = disk, alive' = alive, budget' = budget, acct' = acct, broke' = broke,
  }

  /// The UI's close: Closing is written and saved, with no lock on the UI thread.
  action closeTicket: bool = all {
    mem.up, disk.stage == Ready, budget.close > 0,
    disk' = { ...disk, stage: Closing },
    budget' = { ...budget, close: budget.close - 1 },
    mem' = mem, alive' = alive, acct' = acct, broke' = broke,
  }

  /// The session is stopped and reaped, and its owner lock let go.
  action reap: bool = all {
    mem.up, disk.stage == Closing, mem.known,
    alive' = false,
    mem' = { ...mem, known: false, owner: if (mem.owner == Session) Free else mem.owner },
    disk' = disk, budget' = budget, acct' = acct, broke' = broke,
  }

  /// The close's worker starts: after the reap, at a restart, or on the user's retry.
  action closeStarts: bool = all {
    mem.up, disk.stage == Closing, not(mem.known), w(CW).phase == Idle, not(mem.failed),
    move(CW, { ...idle, phase: WantOwner }),
  }

  // ---- taskman: the worker's steps ----

  action takeOwner: bool = {
    nondet err = faults.oneOf()
    all {
      mem.up, w(CW).phase == WantOwner, mem.owner == Free,
      mem' = if (err) closeEnds(mem, true)
        else { ...mem, owner: Closer, ws: mem.ws.set(CW, { ...w(CW), phase: Waiting }) },
      budget' = { ...budget, fault: spent(err) },
      disk' = disk, alive' = alive, acct' = acct, broke' = broke,
    }
  }

  /// The record lock. An error taking it (a read-only lock folder, say) is an error, not
  /// contention: the import ends, and the close waits for the user.
  action takeLock(s: Slot): bool = {
    nondet err = faults.oneOf()
    all {
      mem.up, w(s).phase == Waiting, mem.lock == Nobody,
      mem' = if (err and s == CW) closeEnds(mem, true)
        else if (err) { ...mem, ws: mem.ws.set(s, idle) }
        else { ...mem, lock: By(s), ws: mem.ws.set(s, { ...w(s), phase: Settle }) },
      budget' = { ...budget, fault: spent(err) },
      disk' = disk, alive' = alive, acct' = acct, broke' = broke,
    }
  }

  /// What a reservation sets the counter to: its total if its objects are in, else the counter
  /// it was made over. `AddOnSettle` adds to the counter instead.
  def settled(r: Resv, kept: bool): int =
    if (BUG == AddOnSettle) { if (kept) disk.charged + r.bytes else disk.charged }
    else if (kept) r.total
    else r.total - r.bytes

  /// Before anything else under the lock, a reservation a crash left is settled: kept in the
  /// counter if its objects are in, dropped if not.
  action settle(s: Slot): bool = {
    val x = w(s)
    all {
      mem.up, x.phase == Settle,
      if (not(disk.resv.on) or BUG == NoSettle) move(s, { ...x, phase: Read })
      else all {
        disk' = { ...disk, charged: settled(disk.resv, disk.resv.tip.subseteq(disk.objs)) },
        mem' = { ...mem, ws: mem.ws.set(s, { ...x, phase: Cleared }) },
        alive' = alive, budget' = budget, acct' = acct, broke' = broke,
      },
    }
  }

  /// The reservation is removed, once the counter has it: after a settle, or the import's count.
  action unreserve(s: Slot): bool = {
    val x = w(s)
    all {
      mem.up, x.phase == Cleared or x.phase == Unreserve,
      disk' = { ...disk, resv: noResv },
      mem' = { ...mem, ws: mem.ws.set(s, {
        ...x, phase: if (x.phase == Cleared) Read else Reread1,
      }) },
      alive' = alive, budget' = budget, acct' = acct, broke' = broke,
    }
  }

  action read(s: Slot): bool = {
    val x = w(s)
    all {
      mem.up, x.phase == Read,
      if (not(reread(s))) move(s, { ...x, phase: Unlock })
      else if (s == CW and BUG == AcceptAny and disk.pub.out != NoOutcome)
        move(s, { ...x, phase: Check, g: disk.pub.g })
      else if (s == CW) move(s, { ...x, phase: Raise })
      else move(s, { ...x, phase: Fetch }),
    }
  }

  /// The close begins a fresh generation: above every g wanted so far, so above any import
  /// already under way.
  action raise: bool = {
    val g = disk.wanted + 1
    all {
      mem.up, w(CW).phase == Raise,
      disk' = { ...disk, wanted: g },
      mem' = { ...mem, ws: mem.ws.set(CW, { ...w(CW), phase: Fetch, g: g }) },
      acct' = {
        ...acct, gc: g, closing: true,
        gcFresh: disk.stage == Closing and not(alive),
      },
      alive' = alive, budget' = budget, broke' = broke,
    }
  }

  /// The fetch takes the clone's branch tip as it is now. It can fail (a timeout, say): then
  /// `none` is published.
  action fetch(s: Slot): bool = {
    val x = w(s)
    nondet err = faults.oneOf()
    all {
      mem.up, x.phase == Fetch,
      mem' = { ...mem, ws: mem.ws.set(s,
        if (err) { ...x, phase: Publish, out: NoOutcome }
        else { ...x, phase: Reserve, tip: disk.tip, at: disk.wanted }) },
      budget' = { ...budget, fault: spent(err) },
      disk' = disk, alive' = alive, acct' = acct, broke' = broke,
    }
  }

  action reserve(s: Slot): bool = {
    val x = w(s)
    all {
      mem.up, x.phase == Reserve,
      disk' = {
        ...disk,
        resv: {
          on: true, bytes: x.tip.exclude(disk.objs).size(), tip: x.tip,
          total: disk.charged + x.tip.exclude(disk.objs).size(),
        },
      },
      mem' = { ...mem, ws: mem.ws.set(s, { ...x, phase: Promote }) },
      alive' = alive, budget' = budget, acct' = acct, broke' = broke,
    }
  }

  action promote(s: Slot): bool = {
    val x = w(s)
    all {
      mem.up, x.phase == Promote,
      disk' = { ...disk, objs: disk.objs.union(x.tip) },
      mem' = { ...mem, ws: mem.ws.set(s, { ...x, phase: Count }) },
      alive' = alive, budget' = budget, acct' = acct, broke' = broke,
    }
  }

  /// The objects in, the counter takes the reservation's total.
  action count(s: Slot): bool = {
    val x = w(s)
    all {
      mem.up, x.phase == Count,
      disk' = { ...disk, charged: settled(disk.resv, true) },
      mem' = { ...mem, ws: mem.ws.set(s, { ...x, phase: Unreserve }) },
      alive' = alive, budget' = budget, acct' = acct, broke' = broke,
    }
  }

  /// A re-read before a ref's transaction. What it finds is used by the transaction, a step
  /// later: the UI writes Closing without the lock, so it can come in between.
  action reread1(s: Slot): bool = {
    val x = w(s)
    all {
      mem.up, x.phase == Reread1,
      move(s, { ...x, ok: reread(s), phase: if (reread(s)) SetImport else Unlock }),
    }
  }

  action setImport(s: Slot): bool = {
    val x = w(s)
    all {
      mem.up, x.phase == SetImport,
      disk' = { ...disk, imp: x.tip },
      broke' = if (x.tip != disk.imp) refMoved(s) else broke,
      mem' = { ...mem, ws: mem.ws.set(s, { ...x, phase: Reread2 }) },
      alive' = alive, budget' = budget, acct' = acct,
    }
  }

  action reread2(s: Slot): bool = {
    val x = w(s)
    all {
      mem.up, x.phase == Reread2,
      move(s, { ...x, ok: reread(s), phase: if (reread(s)) Follow else Unlock }),
    }
  }

  /// One transaction on the branch and `set`, with their old values: it moves the branch only
  /// while the branch is still where taskman last set it.
  action follow(s: Slot): bool = {
    val x = w(s)
    val ours = disk.branch == disk.set
    val moves = (ours or BUG == FollowBlind) and disk.branch != disk.imp
    all {
      mem.up, x.phase == Follow,
      disk' = if (ours or BUG == FollowBlind) { ...disk, branch: disk.imp, set: disk.imp }
        else disk,
      broke' = if (moves) {
        ...refMoved(s), usersBranch: broke.usersBranch or not(ours),
      } else broke,
      mem' = { ...mem, ws: mem.ws.set(s,
        { ...x, phase: Publish, out: if (ours) Fetched else UserBranch }) },
      alive' = alive, budget' = budget, acct' = acct,
    }
  }

  /// Under the lock: published only if its g is above the published one.
  action publish(s: Slot): bool = {
    val x = w(s)
    val g = if (BUG == LateG) disk.wanted else x.g
    val takes = g > disk.pub.g or BUG == NoGCheck
    val p = { g: g, out: x.out, commit: if (x.out == NoOutcome) disk.imp else x.tip, byClose: s == CW }
    all {
      mem.up, x.phase == Publish,
      disk' = if (takes) { ...disk, pub: p } else disk,
      acct' = if (takes and g > acct.peak) { ...acct, peak: g } else acct,
      broke' = {
        ...broke,
        staleTip: broke.staleTip or (takes and x.out != NoOutcome and x.at < g),
      },
      mem' = { ...mem, ws: mem.ws.set(s, { ...x, phase: if (s == CW) Decide else Unlock }) },
      alive' = alive, budget' = budget,
    }
  }

  action unlock(s: Slot): bool = all {
    mem.up, w(s).phase == Unlock,
    mem' = if (s == CW) closeEnds(mem, mem.failed)
      else { ...mem, lock: Nobody, ws: mem.ws.set(s, idle) },
    acct' = if (s == CW) { ...acct, closing: false } else acct,
    disk' = disk, alive' = alive, budget' = budget, broke' = broke,
  }

  /// Only g_close's own published outcome lets the close go on. `none`, or a publish that
  /// didn't take, stops it: it stays Closing, says why, and offers retry or forget.
  action decide: bool = {
    val x = w(CW)
    val goes = disk.pub.g == x.g and disk.pub.out != NoOutcome
    all {
      mem.up, x.phase == Decide,
      if (goes) move(CW, { ...x, phase: Check })
      else all {
        mem' = closeEnds(mem, true), acct' = { ...acct, closing: false },
        disk' = disk, alive' = alive, budget' = budget, broke' = broke,
      },
    }
  }

  /// The removal check: commits not in `import`, or files not committed, are unique work. One
  /// that can't tell keeps the clone.
  action check: bool = {
    nondet err = faults.oneOf()
    val clean = BUG == NoCheck or (not(unique) and not(err))
    all {
      mem.up, w(CW).phase == Check,
      if (clean) all {
        mem' = { ...mem, ws: mem.ws.set(CW, { ...w(CW), phase: Remove }) },
        disk' = disk, acct' = acct,
      } else all {
        disk' = { ...disk, stage: Kept },
        mem' = closeEnds(mem, false), acct' = { ...acct, closing: false },
      },
      budget' = { ...budget, fault: spent(err) },
      alive' = alive, broke' = broke,
    }
  }

  action remove: bool = all {
    mem.up, w(CW).phase == Remove,
    disk' = { ...disk, stage: Removed },
    broke' = {
      ...broke,
      removedEarly: broke.removedEarly or not(and {
        acct.gc >= 0, acct.gcFresh, disk.pub.g == acct.gc, disk.pub.byClose,
        disk.pub.out != NoOutcome,
      }),
      workLost: broke.workLost or unique,
    },
    mem' = closeEnds(mem, false), acct' = { ...acct, closing: false },
    alive' = alive, budget' = budget,
  }

  // ---- the user ----

  /// A refresh raises g as well.
  action refresh: bool = all {
    mem.up, disk.stage == Ready, budget.refresh > 0,
    disk' = { ...disk, wanted: disk.wanted + 1 },
    budget' = { ...budget, refresh: budget.refresh - 1 },
    mem' = mem, alive' = alive, acct' = acct, broke' = broke,
  }

  action retry: bool = all {
    mem.up, mem.failed, disk.stage == Closing,
    mem' = { ...mem, failed: false },
    disk' = disk, alive' = alive, budget' = budget, acct' = acct, broke' = broke,
  }

  /// Forget, confirmed by the user, who was told what's lost. It's taken to wait for the record
  /// lock, as a removal would: the spec doesn't say (clone_import.md).
  action forget: bool = all {
    mem.up, mem.failed, disk.stage == Closing, mem.lock == Nobody or BUG == ForgetUnlocked,
    disk' = { ...disk, stage: Forgotten },
    mem' = { ...mem, failed: false },
    alive' = alive, budget' = budget, acct' = acct, broke' = broke,
  }

  /// The user moves the ticket branch, which makes it theirs.
  action userMoves: bool = all {
    budget.move > 0,
    disk' = { ...disk, branch: disk.branch.union(Set(UserCommit)) },
    budget' = { ...budget, move: budget.move - 1 },
    mem' = mem, alive' = alive, acct' = acct, broke' = broke,
  }

  /// The user opens the ticket's session again, under its owner lock.
  action startSession: bool = all {
    mem.up, disk.stage == Ready, not(alive), mem.owner == Free,
    alive' = true,
    mem' = { ...mem, known: true, owner: Session },
    disk' = disk, budget' = budget, acct' = acct, broke' = broke,
  }

  // ---- the session ----

  /// A commit on the clone's branch, which may or may not take the files with it.
  action commit: bool = {
    val id = 1 + TURNS - budget.commits
    nondet left = Set(false, disk.dirty).oneOf()
    all {
      alive, budget.commits > 0,
      disk' = { ...disk, tip: disk.tip.union(Set(id)), dirty: left },
      budget' = { ...budget, commits: budget.commits - 1 },
      mem' = mem, alive' = alive, acct' = acct, broke' = broke,
    }
  }

  action writeFiles: bool = all {
    alive, not(disk.dirty),
    disk' = { ...disk, dirty: true },
    mem' = mem, alive' = alive, budget' = budget, acct' = acct, broke' = broke,
  }

  /// The Stop hook writes the counter: one more, or any value at all (forged, lower, reset, or the
  /// same again, which is no turn end).
  action writeCounter: bool = {
    nondet v = 0.to(2).oneOf()
    all {
      alive, budget.turns > 0,
      disk' = { ...disk, counter: v },
      budget' = { ...budget, turns: budget.turns - 1 },
      mem' = mem, alive' = alive, acct' = acct, broke' = broke,
    }
  }

  // ---- crashes ----

  /// taskman ends at once: what's in memory and the locks it held go; the files stay. The
  /// session's CLI goes with it, unless `ORPHANS`.
  action crash: bool = {
    nondet survives = maybe(ORPHANS and alive).oneOf()
    all {
      mem.up, budget.crash > 0,
      mem' = {
        up: false, lastSeen: mem.lastSeen, known: false, owner: Free, lock: Nobody,
        ws: Slots.mapBy(_ => idle), failed: false, launched: 0,
      },
      disk' = if (BUG == CrashLosesWanted) { ...disk, wanted: disk.pub.g } else disk,
      alive' = survives,
      budget' = { ...budget, crash: budget.crash - 1 },
      acct' = { ...acct, closing: false },
      broke' = broke,
    }
  }

  /// taskman starts again: it takes the outbox's counter as it finds it, picks up a Closing
  /// record (`closeStarts`) and a wanted g above the published one (`poll`).
  action restart: bool = all {
    not(mem.up),
    mem' = { ...mem, up: true, lastSeen: disk.counter },
    disk' = disk, alive' = alive, budget' = budget, acct' = acct, broke' = broke,
  }

  action init: bool = all {
    disk' = {
      stage: Ready, imp: Base, set: Base, branch: Base, objs: Base, charged: 0, resv: noResv,
      wanted: 0, pub: { g: 0, out: Fetched, commit: Base, byClose: false },
      tip: Base, dirty: false, counter: 0,
    },
    mem' = {
      up: true, lastSeen: 0, known: true, owner: Session, lock: Nobody,
      ws: Slots.mapBy(_ => idle), failed: false, launched: 0,
    },
    alive' = true,
    budget' = {
      turns: TURNS, commits: TURNS, refresh: 1, close: 1, crash: CRASHES, fault: 1, move: 1,
    },
    acct' = { owed: 0, peak: 0, gc: -1, gcFresh: false, closing: false },
    broke' = {
      afterClosing: false, unowned: false, usersBranch: false, staleTip: false,
      removedEarly: false, workLost: false,
    },
  }

  /// One of taskman's steps for worker `s`.
  action works(s: Slot): bool = any {
    takeLock(s), settle(s), unreserve(s), read(s), fetch(s), reserve(s), promote(s), count(s),
    reread1(s), setImport(s), reread2(s), follow(s), publish(s), unlock(s),
  }
  action taskmanActs: bool = any {
    observe, closeStarts, reap, takeOwner, raise, decide, check, remove, restart,
  }
  action worldActs: bool = any {
    silentStop, closeTicket, refresh, retry, forget, userMoves, startSession,
    commit, writeFiles, writeCounter, crash,
  }
  /// Nothing more happens: every budget spent and taskman done.
  action rests: bool = all {
    disk' = disk, mem' = mem, alive' = alive, budget' = budget, acct' = acct, broke' = broke,
  }

  action step: bool = {
    nondet s = Slots.oneOf()
    any { works(s), poll(s), taskmanActs, worldActs, rests }
  }

  // ---- safety ----

  /// Refs. No ref moves with the record past Closing (Kept, Removed, Forgotten), and none by a
  /// refresh once the close holds the record lock and has begun g_close. The close's own import
  /// moves refs only while the record is Closing.
  invariant refsOwned = not(broke.unowned)
  /// Refs, as first worded: no refresh moves a ref once the record is Closing. The design
  /// doesn't hold this (clone_import.md): the UI writes Closing without the lock, between a
  /// refresh's re-read and its transaction.
  invariant refsStopAtClosing = not(broke.afterClosing)
  /// Refs. A branch the user moved stays where they put it.
  invariant usersBranchStays = not(broke.usersBranch)
  /// Imports. The published g never goes down.
  invariant publishedRises = disk.pub.g == acct.peak
  /// Imports. A turn end taskman observed is never forgotten: the wanted g stays at or above it.
  invariant turnEndsKept = acct.owed <= disk.wanted
  /// Imports. A fetched or kept outcome for g holds a tip fetched after g was raised.
  invariant importHoldsTip = not(broke.staleTip)
  /// Imports. No commit is in the user's repository without its bytes counted or reserved first.
  invariant chargedCoversDisk =
    disk.objs.size() - 1 <= disk.charged + (if (disk.resv.on) disk.resv.bytes else 0)
  /// The imports' crash test: with no reservation on disk, the byte counter matches the disk,
  /// whatever step a crash came at.
  invariant chargeMatchesDisk = disk.resv.on or disk.objs.size() - 1 == disk.charged
  /// The close. Removal only after g_close's own published outcome, begun with the record Closing
  /// and the session gone.
  invariant removalEarned = not(broke.removedEarly)
  /// The close. Unique work is never removed: no commit outside `import`, no file not committed.
  invariant workKept = not(broke.workLost)

  // ---- liveness ----

  /// taskman's own steps happen while they can: the TUI's poll and the worker's steps (the
  /// locks strongly, as another holder may take them in between), and it starts again after a
  /// crash. The session and the user aren't assumed to do anything.
  temporal fair = and {
    weakFair(observe, vars), weakFair(closeStarts, vars), weakFair(reap, vars),
    strongFair(takeOwner, vars), weakFair(raise, vars), weakFair(decide, vars),
    weakFair(check, vars), weakFair(remove, vars), weakFair(restart, vars),
    Slots.forall(s => and {
      weakFair(poll(s), vars), strongFair(takeLock(s), vars), weakFair(settle(s), vars),
      weakFair(unreserve(s), vars), weakFair(read(s), vars), weakFair(fetch(s), vars),
      weakFair(reserve(s), vars), weakFair(promote(s), vars), weakFair(count(s), vars),
      weakFair(reread1(s), vars), weakFair(setImport(s), vars), weakFair(reread2(s), vars),
      weakFair(follow(s), vars), weakFair(publish(s), vars), weakFair(unlock(s), vars),
    }),
  }
  // Every raise of g is bounded (turns, a refresh, the close's tries), so "again and again the
  // published g catches up with the wanted one" says that every wanted g is published in the end:
  // after the last raise, it catches up with all of them. Said so, each is one property for the
  // checker, not one for each g.

  /// Imports. Every wanted g is published while the record is Ready; past Ready, the close's
  /// g_close is above it.
  temporal wantedPublished = fair implies
    always(eventually(disk.stage != Ready or disk.pub.g >= disk.wanted))
  /// Imports. Every observed turn end leads to an outcome published for a g at or above it.
  temporal turnsPublished = fair implies
    always(eventually(disk.stage != Ready or disk.pub.g >= acct.owed))
  /// The close. A close ends: the clone removed or kept, or the close waiting for the user.
  temporal closeFinishes = fair implies
    always(disk.stage == Closing implies
      eventually(disk.stage != Closing or (mem.up and mem.failed)))

  // ---- what must be reachable, or the properties above hold idly ----

  observation removedAfterWork = disk.stage == Removed and disk.imp.size() >= 2
  observation keptForFiles = disk.stage == Kept and disk.dirty and disk.tip.subseteq(disk.imp)
  observation userKeepsBranch = disk.pub.out == UserBranch
  observation lateResultIgnored = and {
    disk.stage == Closing, w(CW).phase == Decide, disk.pub.g == w(CW).g,
    Refreshers.exists(s => w(s).phase == Waiting or w(s).phase == Read),
  }
  observation crashThenRemoved = disk.stage == Removed and budget.crash == 0
  observation turnEndByLowerCounter = disk.counter < mem.lastSeen and mem.up
  /// A refresh's fetched outcome is the published one as the close begins g_close.
  observation closeSeesRefreshResult = and {
    disk.stage == Closing, w(CW).phase == Raise, not(disk.pub.byClose), disk.pub.out == Fetched,
    disk.pub.g > 0,
  }
  /// A crash left a reservation whose objects are in (kept when settled), and one whose objects
  /// aren't (dropped).
  observation crashLeftObjectsIn = and {
    not(mem.up), disk.resv.on, disk.resv.bytes > 0, disk.resv.tip.subseteq(disk.objs),
  }
  observation crashLeftObjectsOut = and {
    not(mem.up), disk.resv.on, disk.resv.bytes > 0, not(disk.resv.tip.subseteq(disk.objs)),
  }
  observation olderPublishRefused =
    Refreshers.exists(s => w(s).phase == Publish and w(s).g <= disk.pub.g and w(s).g > 0)
}
