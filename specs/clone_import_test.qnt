// -*- mode: Bluespec; -*-
// The import and close spec as it should be (`ok`), and once for each rule broken on purpose.
// clone_import_check.sh requires that every property holds in `ok` (but the one the design is
// known not to hold, `refsStopAtClosing`), and that each broken rule fails its own property. The
// liveness properties are checked in the small model (`small` and the ones named after it), and
// `orphans` is the design with a session's CLI that outlives taskman's crash.

module ok {
  import bugs.* from "./clone_import"
  import clone_import(BUG = NoBug, SLOTS = 2, CRASHES = 1, TURNS = 2, ORPHANS = false).* from "./clone_import"
}
module small {
  import bugs.* from "./clone_import"
  import clone_import(BUG = NoBug, SLOTS = 1, CRASHES = 1, TURNS = 2, ORPHANS = false).* from "./clone_import"
}
module orphans {
  import bugs.* from "./clone_import"
  import clone_import(BUG = NoBug, SLOTS = 1, CRASHES = 1, TURNS = 2, ORPHANS = true).* from "./clone_import"
}
module acceptAny {
  import bugs.* from "./clone_import"
  import clone_import(BUG = AcceptAny, SLOTS = 2, CRASHES = 1, TURNS = 2, ORPHANS = false).* from "./clone_import"
}
module noGCheck {
  import bugs.* from "./clone_import"
  import clone_import(BUG = NoGCheck, SLOTS = 2, CRASHES = 1, TURNS = 2, ORPHANS = false).* from "./clone_import"
}
module noReread {
  import bugs.* from "./clone_import"
  import clone_import(BUG = NoReread, SLOTS = 2, CRASHES = 1, TURNS = 2, ORPHANS = false).* from "./clone_import"
}
module edgeCounter {
  import bugs.* from "./clone_import"
  import clone_import(BUG = EdgeCounter, SLOTS = 2, CRASHES = 1, TURNS = 2, ORPHANS = false).* from "./clone_import"
}
module crashLosesWanted {
  import bugs.* from "./clone_import"
  import clone_import(BUG = CrashLosesWanted, SLOTS = 2, CRASHES = 1, TURNS = 2, ORPHANS = false).* from "./clone_import"
}
module noCheck {
  import bugs.* from "./clone_import"
  import clone_import(BUG = NoCheck, SLOTS = 2, CRASHES = 1, TURNS = 2, ORPHANS = false).* from "./clone_import"
}
module followBlind {
  import bugs.* from "./clone_import"
  import clone_import(BUG = FollowBlind, SLOTS = 2, CRASHES = 1, TURNS = 2, ORPHANS = false).* from "./clone_import"
}
module lateG {
  import bugs.* from "./clone_import"
  import clone_import(BUG = LateG, SLOTS = 2, CRASHES = 1, TURNS = 2, ORPHANS = false).* from "./clone_import"
}
module smallCrashLosesWanted {
  import bugs.* from "./clone_import"
  import clone_import(BUG = CrashLosesWanted, SLOTS = 1, CRASHES = 1, TURNS = 2, ORPHANS = false).* from "./clone_import"
}
module smallPollOnce {
  import bugs.* from "./clone_import"
  import clone_import(BUG = PollOnce, SLOTS = 1, CRASHES = 1, TURNS = 2, ORPHANS = false).* from "./clone_import"
}
module noSettle {
  import bugs.* from "./clone_import"
  import clone_import(BUG = NoSettle, SLOTS = 2, CRASHES = 1, TURNS = 2, ORPHANS = false).* from "./clone_import"
}
module addOnSettle {
  import bugs.* from "./clone_import"
  import clone_import(BUG = AddOnSettle, SLOTS = 2, CRASHES = 1, TURNS = 2, ORPHANS = false).* from "./clone_import"
}
module forgetUnlocked {
  import bugs.* from "./clone_import"
  import clone_import(BUG = ForgetUnlocked, SLOTS = 2, CRASHES = 1, TURNS = 2, ORPHANS = false).* from "./clone_import"
}
