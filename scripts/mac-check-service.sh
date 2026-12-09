#!/usr/bin/env bash
# FOR A MAC USER ACCOUNT MADE FOR THIS CHECK ONLY. Never run it in the account you use.
#
# Checks `taskman service` against a real launchd: it installs the service with a scratch project
# in ~/Documents whose session runs a stub CLI, kills taskman until the service gives up, attaches,
# quits, asks you to log out and in again, has you turn taskman off and on under Login Items, and
# uninstalls it. That changes the account's LaunchAgents, Login Items and taskman state. Make a
# standard user for it (System Settings > Users & Groups), log in to it at the Mac, run this in
# Terminal there, and delete the account afterwards.
#
#   scripts/mac-check-service.sh --this-is-a-test-account before-logout
#   log out (Apple menu > Log Out) and in again, or restart the Mac, then in Terminal:
#   scripts/mac-check-service.sh --this-is-a-test-account after-login
#
# It uses the taskman on PATH, or the one TASKMAN names (a build of a branch, say), and needs tmux
# 3.2 or newer. Each step prints PASS, FAIL, SKIP (with why) or a NOTE of what you said; paste
# the summary back.
set -u

if [ "${1:-}" != "--this-is-a-test-account" ]; then
  sed -n '2,17p' "$0" | sed 's/^# \{0,1\}//'
  echo
  echo "Refusing: pass --this-is-a-test-account, and run it only in an account made for it." >&2
  exit 2
fi
phase="${2:-}"
case "$phase" in
  before-logout | after-login) ;;
  *)
    echo "Say which part: before-logout or after-login" >&2
    exit 2
    ;;
esac

refuse() {
  echo "Refusing: $*" >&2
  exit 2
}
[ "$(uname -s)" = Darwin ] || refuse "this is for macOS."
[ "$(id -u)" -ne 0 ] || refuse "run it as the account's user, not root."
uid=$(id -u)
label=io.github.sanagnos.taskman
agent="$HOME/Library/LaunchAgents/$label.plist"
log="$HOME/Library/Logs/taskman/service.log"
launchctl print "gui/$uid" >/dev/null 2>&1 ||
  refuse "this account isn't logged in at the Mac: log in to it there, then run this in Terminal."
# taskman's own folders, where the service will look: an account made for this sets none of these.
for var in XDG_STATE_HOME XDG_CONFIG_HOME TASKMAN_CONFIG; do
  [ -z "${!var:-}" ] || refuse "$var is set: a new account doesn't set it."
done
state="$HOME/.local/state/taskman"
config="$HOME/.config/taskman"
record="$HOME/.taskman-mac-check"
if [ "$phase" = before-logout ] && [ ! -e "$record" ]; then
  for used in "$state" "$config" "$agent"; do
    [ ! -e "$used" ] || refuse "$used exists: this account has used taskman, so it isn't new."
  done
fi
[ "$phase" = before-logout ] || [ -e "$record/pid-before-logout" ] ||
  refuse "run before-logout first, to the end."

printf 'This changes LaunchAgents, Login Items and taskman state for %s.\n' "$USER"
printf 'Type "test account" if this account was made for this check: '
read -r answer
[ "$answer" = "test account" ] || refuse "not confirmed."

taskman="${TASKMAN:-$(command -v taskman || true)}"
[ -x "$taskman" ] || refuse "no taskman on PATH; install it, or set TASKMAN to a binary."
# The service's tmux, by the name the taskman under test gives it: a release's is `taskman`, a
# build from source's `taskman-dev` (its `attach --help` says which).
tmux_name=$("$taskman" attach --help | sed -n 's/.*tmux -N -L \([^ ]*\) attach.*/\1/p')
[ -n "$tmux_name" ] || {
  echo "Couldn't tell the service's tmux name from: $taskman attach --help" >&2
  exit 1
}
svc_tmux() { tmux -L "$tmux_name" "$@"; }
command -v tmux >/dev/null || refuse "tmux isn't installed (brew install tmux)."

passes=0
fails=0
skips=0
results=()
pass() {
  passes=$((passes + 1))
  results+=("PASS $*")
  echo "PASS $*"
}
fail() {
  fails=$((fails + 1))
  results+=("FAIL $*")
  echo "FAIL $*"
}
skip() {
  skips=$((skips + 1))
  results+=("SKIP $*")
  echo "SKIP $*"
}
note() {
  results+=("NOTE $*")
  echo "NOTE $*"
}
check() { # check "what" command...: PASS when the command succeeds
  local what="$1"
  shift
  if "$@"; then pass "$what"; else fail "$what"; fi
}
# Asks a yes/no question; PASS on yes.
ask() {
  local reply
  printf '%s [y/n] ' "$1"
  read -r reply
  case "$reply" in y | Y | yes) pass "$1" ;; *) fail "$1" ;; esac
}
# Waits for Enter after saying what to do.
await() {
  printf '%s\nPress Enter when done. ' "$1"
  read -r _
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
status_says() { "$taskman" service status 2>&1 | grep -q "$1"; }
loaded() { launchctl print "gui/$uid/$label" >/dev/null 2>&1; }
session_up() { svc_tmux has-session -t taskman 2>/dev/null; }
no_server() { ! svc_tmux list-sessions >/dev/null 2>&1; }
pane_pid() { svc_tmux display-message -p -t taskman '#{pane_pid}' 2>/dev/null; }
# Whether taskman's heartbeat is under 3 seconds old: it runs and holds the state.
beating() {
  local at
  at=$(stat -f %m "$state/inbox/alive" 2>/dev/null) && [ $(($(date +%s) - at)) -lt 3 ]
}
# The pane's pid once it's taskman, running and not $1: a restarted one.
started_pane() {
  local pid
  pid=$(pane_pid) && [ -n "$pid" ] && [ "$pid" != "${1:-}" ] &&
    ps -p "$pid" -o comm= 2>/dev/null | grep -q 'taskman$' && beating
}
# The running taskman's pid, other than $1; empty after a minute without one.
taskman_pid() {
  wait_until 60 started_pane "${1:-}" && pane_pid
}
# What the session's stub CLI wrote as it started, from this boot: `pid`, `pwd`, `readable` and
# `PATH` lines.
cli_file="$record/cli"
boot=$(sysctl -n kern.boottime)
cli_says() { sed -n "s/^$1 //p" "$cli_file" 2>/dev/null; }
cli_pid() {
  local pid
  pid=$(cli_says pid) && [ -n "$pid" ] && [ "$(cli_says boot)" = "$boot" ] &&
    [ "$(ps -p "$pid" -o command= 2>/dev/null)" = "sleep 1000000" ] && echo "$pid"
}
# Whether a file is whole JSON, read with JavaScript for Automation (no python3 on a new Mac).
json_ok() {
  osascript -l JavaScript -e 'function run(argv) {
    ObjC.import("Foundation");
    JSON.parse($.NSString.stringWithContentsOfFileEncodingError(argv[0], 4, null).js);
  }' "$1" >/dev/null 2>&1
}
# Attaches from a tmux of the account's own, which gives attach a terminal (TMUX emptied, as
# attach refuses inside another tmux), and waits for the service's session.
attach() {
  tmux kill-session -t mac-check-attach 2>/dev/null
  tmux new-session -d -s mac-check-attach "TMUX= '$taskman' attach"
  wait_until 60 session_up
}
# Quits the service's taskman from its own screen, as ctrl+a q, then Enter.
quit() {
  svc_tmux send-keys -t taskman C-a q
  dialog() { svc_tmux capture-pane -p -t taskman | grep -q 'Quit taskman?'; }
  wait_until 20 dialog && svc_tmux send-keys -t taskman Enter
}
summary() {
  echo
  echo "---- taskman service on macOS $(sw_vers -productVersion) ($(uname -m)), $(tmux -V)," \
    "$("$taskman" --version)"
  printf '%s\n' "${results[@]}"
  echo "$passes passed, $fails failed, $skips skipped"
}

if [ "$phase" = before-logout ]; then
  marker="$record/bin"
  mkdir -p "$record" "$marker"
  # The session's CLI: a stub named claude, found through the PATH install records, which notes
  # its pid, its folder, whether it can read it and its PATH, then waits.
  cat >"$marker/claude" <<EOF
#!/bin/sh
case "\$*" in *--version*) echo "2.1.0 (Claude Code)"; exit 0 ;; esac
{
  echo "pid \$\$"
  echo "boot \$(sysctl -n kern.boottime)"
  echo "pwd \$(pwd)"
  if ls . >/dev/null 2>&1; then echo "readable yes"; else echo "readable no"; fi
  echo "PATH \$PATH"
  echo "LANG \${LANG:-}"
} > '$cli_file'
exec sleep 1000000
EOF
  chmod 755 "$marker/claude"
  # A scratch project in Documents, which macOS guards, with one ticket whose session starts with
  # taskman.
  project="$HOME/Documents/taskman-mac-check"
  mkdir -p "$project/workplan/todo"
  echo "# Mac check" >"$project/workplan/todo/ENG-1-mac-check.md"
  if [ ! -e "$state/tickets.json" ]; then
    mkdir -p "$state"
    printf '%s' "{\"projects\": [{\"name\": \"mac-check\", \"repo\": \"$project\", \"tracker\":
      {\"provider\": \"local\", \"site\": \"workplan\", \"key\": \"ENG\"}}],
      \"tickets\": [{\"key\": \"ENG-1\", \"repo\": \"$project\", \"cwd\": \"$project\"}]}" \
      >"$state/tickets.json"
  fi
  export PATH="$marker:$PATH"

  check "install" "$taskman" service install
  check "the agent is in ~/Library/LaunchAgents" test -f "$agent"
  check "the agent is a valid property list" plutil -lint -s "$agent"
  check "launchd has it loaded" loaded
  ask "Did macOS show a \"Background Items Added\" notification?"
  check "status says running" wait_until 30 status_says '^running'
  pid=$(taskman_pid)
  if [ -n "$pid" ]; then
    pass "taskman runs in the service's tmux (pid $pid)"
    check "a taskman started by hand points to the service" \
      sh -c "'$taskman' </dev/null 2>&1 | grep -q 'running in the background already'"
  else
    fail "taskman runs in the service's tmux"
  fi

  if wait_until 30 cli_pid >/dev/null; then
    pass "the session's CLI started in ~/Documents (pid $(cli_pid))"
    if [ "$(cli_says readable)" = yes ]; then
      pass "the session's CLI can read its project in ~/Documents"
    else
      fail "the session's CLI can read its project in ~/Documents (macOS refused it)"
    fi
    if [ -z "${LANG:-}" ]; then
      skip "the session's locale is this shell's: this shell sets no LANG"
    else
      check "the session's locale is this shell's ($LANG)" test "$(cli_says LANG)" = "$LANG"
    fi
    if cli_says PATH | tr ':' '\n' | grep -qxF "$marker"; then
      pass "the session's PATH has the one install recorded"
    else
      fail "the session's PATH has the one install recorded ($marker isn't in it)"
    fi
  else
    fail "the session's CLI started in ~/Documents (did macOS ask about Documents? see its log)"
    skip "the CLI's folder and PATH: no CLI to look at"
  fi
  ask "Did macOS ask whether taskman may use files in Documents? (y if it asked, n if not)"

  # A crash: launchd starts it again, ThrottleInterval (10s) after the last start.
  pid=$(taskman_pid)
  if [ -z "$pid" ]; then
    skip "a killed taskman is started again: no taskman to kill"
  else
    kill -9 "$pid"
    check "a killed taskman is started again" wait_until 40 started_pane "$pid"
  fi
  # Until the supervisor gives up: 5 starts in 10 minutes, install's included.
  kills=0
  while ! status_says 'started 5 times in 10 minutes' && [ $kills -lt 8 ]; do
    pid=$(taskman_pid) || break
    kill -9 "$pid"
    kills=$((kills + 1))
    restarted_or_given_up() { status_says 'started 5 times in 10 minutes' || started_pane "$pid"; }
    wait_until 40 restarted_or_given_up
  done
  check "the service gives up after repeated crashes" \
    status_says 'started 5 times in 10 minutes, so taskman stopped starting it'
  check "and leaves no tmux server" wait_until 10 no_server
  check "a give-up's log says why" grep -q 'stopped starting it' "$log"

  check "taskman attach starts it again" attach
  pid=$(taskman_pid)
  if [ -z "$pid" ]; then
    fail "taskman runs after attach"
    skip "a quit: no taskman to quit"
  elif quit; then
    check "a quit stops the service" wait_until 45 status_says 'taskman was quit'
    sleep 15
    check "and it stays stopped" no_server
    check "launchd keeps it loaded, for the next login" loaded
  else
    fail "the quit dialog opened"
  fi
  tmux kill-session -t mac-check-attach 2>/dev/null

  check "taskman attach starts it after a quit" attach
  tmux kill-session -t mac-check-attach 2>/dev/null
  pid=$(taskman_pid)
  if [ -n "$pid" ]; then
    echo "$pid" >"$record/pid-before-logout"
    date +%s >"$record/time-before-logout"
  else
    fail "taskman runs before the logout"
    : >"$record/pid-before-logout"
  fi
  summary | tee "$record/before-logout.txt"
  echo
  echo "Now log out of this account (Apple menu > Log Out) and in again, or restart the Mac."
  echo "Then open Terminal and run:"
  echo "  $0 --this-is-a-test-account after-login"
  exit $((fails > 0))
fi

# ---- after logging in again ----
before=$(cat "$record/pid-before-logout")
check "running after the login" wait_until 60 session_up
pid=$(taskman_pid "$before")
if [ -n "$pid" ]; then pass "a new taskman runs (pid $pid)"; else fail "a new taskman runs"; fi
if [ -n "$before" ] && ps -p "$before" -o comm= 2>/dev/null | grep -q 'taskman$'; then
  fail "the taskman from before the logout ended (pid $before still runs)"
else
  pass "the taskman from before the logout ended"
fi
# Saved between this script's first part and the login's start: by the logout's stop. A save
# since by the new taskman hides it.
before_logout=$(cat "$record/time-before-logout" 2>/dev/null)
saved=$(stat -f %m "$state/tickets.json" 2>/dev/null)
started=$(sort -n "$state/service-starts" 2>/dev/null | tail -n1)
if [ -z "$before_logout" ] || [ -z "$saved" ] || [ -z "$started" ]; then
  skip "it saved as the logout stopped it: no times to compare"
elif [ "$saved" -gt "$started" ]; then
  skip "it saved as the logout stopped it: taskman has saved again since the login"
else
  check "it saved as the logout stopped it" test "$saved" -ge "$before_logout"
fi
check "tickets.json is whole" json_ok "$state/tickets.json"
if wait_until 30 cli_pid >/dev/null; then
  pass "the session's CLI runs again (pid $(cli_pid))"
else
  fail "the session's CLI runs again"
fi

echo
echo "Open System Settings > General > Login Items & Extensions."
printf 'What name does it show for taskman under "Allow in the Background"? '
read -r shown
note "Login Items shows taskman as: ${shown:-(nothing typed)}"
await "Turn taskman off there."
sleep 3
note "turned off, taskman's service was: $(launchctl print "gui/$uid/$label" >/dev/null 2>&1 &&
  echo "still loaded" || echo "unloaded")"
out=$("$taskman" service install 2>&1)
if printf '%s\n' "$out" | grep -q 'Login Items & Extensions'; then
  pass "with it turned off, install says where to turn it on"
else
  # launchd may load it and never start it: status says so a while after.
  note "turned off, install said: $(printf '%s' "$out" | head -n2 | tr '\n' ' ')"
  check "with it turned off, status says where to turn it on" \
    wait_until 40 status_says 'Login Items & Extensions'
fi
await "Turn taskman on again there."
sleep 3
check "with it turned on again, install starts it" "$taskman" service install
check "status says running" wait_until 30 status_says '^running'

check "service uninstall" "$taskman" service uninstall
check "the agent is gone" test ! -e "$agent"
check "launchd no longer has it" sh -c "! launchctl print gui/$uid/$label >/dev/null 2>&1"
check "no tmux server is left" wait_until 10 no_server
check "the log stays" test -e "$log"
check "status says not installed" status_says '^not installed'
summary | tee "$record/after-login.txt"
echo
echo "Done. Delete this account in System Settings > Users & Groups when you've pasted the summary."
exit $((fails > 0))
