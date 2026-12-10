#!/usr/bin/env bash
# CI's macOS service job: `taskman service` on the runner's real launchd. GitHub's macOS runners
# are throwaway machines with their user logged in (the job checks `launchctl print gui/UID`
# first); this changes that user's LaunchAgents and taskman state, so it refuses outside CI.
#
# It installs the service with the binary in TASKMAN (target/debug/taskman by default), checks the
# agent and that launchd runs taskman, kills taskman and sees it started again, quits it from its
# screen, attaches, unloads it as a logout would, stops by force a taskman that won't quit, has
# the supervisor give up after repeated crashes, and uninstalls it. Each step prints PASS or FAIL;
# it exits 1 if any failed, after printing the service's log.
set -u

# Set by GitHub on its own runners, not on a Mac of yours that exports CI.
[ "${CI:-}" = true ] && [ "${GITHUB_ACTIONS:-}" = true ] &&
  [ "${RUNNER_ENVIRONMENT:-}" = github-hosted ] || {
  echo "Refusing: this is for a throwaway macOS runner GitHub hosts." >&2
  exit 2
}
[ "$(uname -s)" = Darwin ] || {
  echo "Refusing: this is for macOS." >&2
  exit 2
}
taskman="${TASKMAN:-$PWD/target/debug/taskman}"
[ -x "$taskman" ] || {
  echo "No taskman at $taskman: build it first (cargo build)." >&2
  exit 2
}
uid=$(id -u)
label=io.github.sanagnos.taskman
# The service's tmux, by the name the taskman under test gives it: a release's is `taskman`, a
# build from source's `taskman-dev` (its `attach --help` says which).
tmux_name=$("$taskman" attach --help | sed -n 's/.*tmux -N -L \([^ ]*\) attach.*/\1/p')
[ -n "$tmux_name" ] || {
  echo "Couldn't tell the service's tmux name from: $taskman attach --help" >&2
  exit 2
}
svc_tmux() { tmux -L "$tmux_name" "$@"; }
agent="$HOME/Library/LaunchAgents/$label.plist"
log="$HOME/Library/Logs/taskman/service.log"
state="$HOME/.local/state/taskman"

fails=0
pass() { echo "PASS $*"; }
fail() {
  fails=$((fails + 1))
  echo "FAIL $*"
}
check() { # check "what" command...: PASS when the command succeeds
  local what="$1"
  shift
  if "$@"; then pass "$what"; else fail "$what"; fi
}
# Waits up to $1 seconds for the rest to succeed.
wait_until() {
  local until=$((SECONDS + $1))
  shift
  until "$@"; do
    [ $SECONDS -lt $until ] || return 1
    sleep 0.5
  done
}
loaded() { launchctl print "gui/$uid/$label" >/dev/null 2>&1; }
unloaded() { ! loaded; }
status_says() { "$taskman" service status 2>&1 | grep -q "$1"; }
# Asks tmux only once taskman runs: a client before the supervisor's start would load the
# tmux.conf in its place.
session_up() { beating && svc_tmux has-session -t taskman 2>/dev/null; }
no_server() { ! svc_tmux list-sessions >/dev/null 2>&1; }
pane_pid() { svc_tmux display-message -p -t taskman '#{pane_pid}' 2>/dev/null; }
server_pid() { svc_tmux display-message -p '#{pid}' 2>/dev/null; }
# The supervisor's pid, as launchd has it.
supervisor_pid() { launchctl print "gui/$uid/$label" 2>/dev/null | awk '$1 == "pid" {print $3}'; }
gone() { ! kill -0 "$1" 2>/dev/null; }
# Whether taskman's heartbeat is under 3 seconds old: it runs and holds the state.
beating() {
  local at
  at=$(stat -f %m "$state/inbox/alive" 2>/dev/null) && [ $(($(date +%s) - at)) -lt 3 ]
}
# The pane's pid once it's taskman, running and not $1: a restarted one.
started_pane() {
  local pid
  beating && pid=$(pane_pid) && [ -n "$pid" ] && [ "$pid" != "${1:-}" ] &&
    ps -p "$pid" -o comm= 2>/dev/null | grep -q 'taskman$'
}
# The running taskman's pid, other than $1; empty after a minute without one.
taskman_pid() {
  wait_until 60 started_pane "${1:-}" && pane_pid
}
# Attaches from a tmux of the runner's own, which gives attach a terminal.
attach() {
  tmux kill-session -t ci-attach 2>/dev/null
  tmux new-session -d -s ci-attach -x 120 -y 40 "TMUX= '$taskman' attach"
  wait_until 60 session_up
}
# The test settings below off again, for what launchd starts after them.
forced_off() {
  launchctl unsetenv TASKMAN_TEST_PANE_IGNORES_STOPS 2>/dev/null
  launchctl unsetenv TASKMAN_TEST_STOP_MS 2>/dev/null
}
finish() {
  # An exit outside a check (an error in this script) fails too.
  local rc=$?
  tmux kill-session -t ci-attach 2>/dev/null
  forced_off
  if [ $fails -gt 0 ]; then
    echo
    echo "---- taskman service status"
    "$taskman" service status 2>&1
    echo "---- launchctl print gui/$uid/$label"
    launchctl print "gui/$uid/$label" 2>&1 | head -n 60
    echo "---- $log"
    cat "$log" 2>/dev/null
    echo "---- the agent"
    cat "$agent" 2>/dev/null
  fi
  # Nothing left running on the runner, whatever failed.
  "$taskman" service uninstall >/dev/null 2>&1
  echo
  echo "$fails failed"
  [ $rc -eq 0 ] || echo "the script ended early, with status $rc"
  exit $((fails > 0 || rc != 0))
}
trap finish EXIT

check "someone is logged in (gui/$uid)" sh -c "launchctl print gui/$uid >/dev/null"
check "install" "$taskman" service install
check "the agent is a valid property list" plutil -lint "$agent"
program=$(/usr/libexec/PlistBuddy -c 'Print :ProgramArguments:0' "$agent" 2>/dev/null)
check "the agent runs taskman itself ($program)" test "$program" = "$taskman"
check "launchd has it loaded" loaded
check "status says running" wait_until 60 status_says '^running'
pid=$(taskman_pid)
if [ -n "$pid" ]; then
  pass "taskman runs in the service's tmux (pid $pid)"
  check "a taskman started by hand points to the service" \
    sh -c "'$taskman' </dev/null 2>&1 | grep -q 'running in the background already'"
  # The tmux server runs in the foreground, as the supervisor's child, in the job's process
  # group: launchd ends it with the job, however the job ends.
  server=$(server_pid)
  supervisor=$(supervisor_pid)
  check "the tmux server ($server) is the supervisor's ($supervisor) child" \
    test -n "$server" -a "$(ps -o ppid= -p "$server" | tr -d ' ')" = "$supervisor"
  check "in the supervisor's process group" \
    test "$(ps -o pgid= -p "$server" | tr -d ' ')" = "$(ps -o pgid= -p "$supervisor" | tr -d ' ')"
  # What a session's CLI can reach from a pane: the login session's bootstrap namespace, the
  # pasteboard and the user's keychains (44: the item isn't there, so the keychain was searched).
  out="$HOME/ci-pane"
  rm -rf "$out" && mkdir -p "$out"
  # `taskman:`, the session: `taskman` alone is its window, named after taskman, whose index is
  # in use.
  svc_tmux new-window -d -t taskman: "launchctl managername >'$out/manager' 2>&1;
    echo ci-\$\$ >'$out/want'; cat '$out/want' | pbcopy; pbpaste >'$out/paste' 2>&1;
    security find-generic-password -s taskman-ci-none >/dev/null 2>&1; echo \$? >'$out/keychain';
    touch '$out/done'"
  if wait_until 20 test -e "$out/done"; then
    check "a pane is in the login session ($(cat "$out/manager"))" grep -qx Aqua "$out/manager"
    check "a pane reaches the pasteboard" cmp -s "$out/want" "$out/paste"
    check "a pane searches the keychain (status $(cat "$out/keychain"))" \
      grep -qx 44 "$out/keychain"
  else
    fail "a command ran in a pane of the service's tmux"
  fi
  kill -9 "$pid"
  check "a killed taskman is started again" wait_until 60 started_pane "$pid"
else
  fail "taskman runs in the service's tmux"
fi

pid=$(taskman_pid)
if [ -z "$pid" ]; then
  fail "a quit: no taskman to quit"
else
  svc_tmux send-keys -t taskman C-a q
  dialog() { svc_tmux capture-pane -p -t taskman | grep -q 'Quit taskman?'; }
  if wait_until 20 dialog; then
    svc_tmux send-keys -t taskman Enter
    check "a quit stops the service" wait_until 45 status_says 'taskman was quit'
    check "and leaves no tmux server" wait_until 10 no_server
    sleep 15
    check "and it stays stopped" no_server
    check "launchd keeps it loaded" loaded
  else
    fail "the quit dialog opened"
  fi
fi

check "taskman attach starts it again" attach
pid=$(taskman_pid)
if [ -z "$pid" ]; then
  fail "taskman runs after attach"
else
  # As a logout does: launchd stops the job, and taskman saves and quits within ExitTimeOut.
  t0=$SECONDS
  launchctl bootout "gui/$uid/$label" 2>/dev/null
  check "an unload stops it" wait_until 60 unloaded
  check "within ExitTimeOut (took $((SECONDS - t0))s)" test $((SECONDS - t0)) -lt 45
  check "and leaves no tmux server" wait_until 10 no_server
  check "taskman quit, saving, rather than being killed" test ! -e "$state/inbox/alive"
  recorded=$(head -n1 "$state/service-stopped" 2>/dev/null)
  check "the supervisor recorded a quit ($recorded)" test "$recorded" = quit
fi

# A taskman that won't quit, and a supervisor that waits 4 seconds rather than 40 for it: test
# settings debug builds read, given to the jobs launchd starts from here on.
check "launchctl setenv takes the test settings" sh -c \
  'launchctl setenv TASKMAN_TEST_PANE_IGNORES_STOPS 1 && launchctl setenv TASKMAN_TEST_STOP_MS 4000'
check "taskman attach loads it with a taskman that won't quit" attach
pid=$(taskman_pid)
if [ -z "$pid" ]; then
  fail "taskman runs, ignoring stops"
elif ! svc_tmux show-environment -g TASKMAN_TEST_PANE_IGNORES_STOPS >/dev/null 2>&1; then
  fail "the test settings reached the service: launchctl setenv didn't reach launchd's job"
else
  pass "the test settings reached the service"
  # A stop, as launchd's own: SIGTERM to the supervisor. It stays loaded, so status reads why.
  t0=$SECONDS
  launchctl kill 15 "gui/$uid/$label"
  check "a stop ends it by force" wait_until 60 no_server
  took=$((SECONDS - t0))
  # Not before the bound: a taskman that quit wouldn't show the forced stop.
  check "after the 4s bound, not before (took ${took}s)" test $took -ge 3 -a $took -lt 15
  check "the stuck taskman's own process ended" \
    wait_until 15 sh -c "! kill -0 $pid 2>/dev/null"
  recorded=$(head -n1 "$state/service-stopped" 2>/dev/null)
  check "the supervisor recorded a forced stop ($recorded)" test "$recorded" = forced
  check "status says so" wait_until 10 status_says 'stopped by force'
  sleep 15
  check "and it isn't started again" no_server
fi
forced_off
tmux kill-session -t ci-attach 2>/dev/null

check "taskman attach loads and starts it again" attach
tmux kill-session -t ci-attach 2>/dev/null
# The supervisor killed outright: launchd ends its process group, the tmux server with it, and
# starts the job again (a start the give-up below counts).
server=$(server_pid)
if [ -n "$(taskman_pid)" ] && [ -n "$server" ]; then
  launchctl kill 9 "gui/$uid/$label"
  check "a killed supervisor's tmux server ($server) ends with it" wait_until 15 gone "$server"
else
  fail "the service runs, for its supervisor to be killed"
fi
# Until the supervisor gives up: 5 starts in 10 minutes, attach's included.
kills=0
gave_up() { status_says 'started 5 times in 10 minutes'; }
while ! gave_up && [ $kills -lt 8 ]; do
  pid=$(taskman_pid) || break
  kill -9 "$pid"
  kills=$((kills + 1))
  restarted_or_given_up() { gave_up || started_pane "$pid"; }
  wait_until 60 restarted_or_given_up
done
check "the service gives up after repeated crashes ($kills kills)" gave_up
check "and leaves no tmux server" wait_until 10 no_server
check "its log says why" grep -q 'stopped starting it' "$log"

check "service uninstall" "$taskman" service uninstall
check "the agent is gone" test ! -e "$agent"
check "launchd no longer has it" unloaded
check "no tmux server is left" no_server
check "status says not installed" status_says '^not installed'
