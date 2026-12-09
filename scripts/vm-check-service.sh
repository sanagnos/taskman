#!/usr/bin/env bash
# FOR A THROWAWAY LINUX VM ONLY. Never run this on a machine you use.
#
# Checks `taskman service` against a real systemd: it installs the service with a scratch project
# whose session runs a stub CLI, turns lingering on, reboots the machine (you do), restarts sshd
# (with sudo), stops, kills and restarts taskman until systemd gives up on it, and uninstalls it.
# That changes your user's systemd services, lingering and taskman state, and restarts sshd for
# the whole machine. Run it on a fresh VM you'll delete afterwards (Ubuntu 24.04, Debian 12), as a
# normal user with sudo, logged in over ssh, never as root.
#
#   scripts/vm-check-service.sh --this-is-a-throwaway-vm before-reboot
#   sudo reboot, log in over ssh again, then:
#   scripts/vm-check-service.sh --this-is-a-throwaway-vm after-reboot
#
# It uses the taskman on PATH, or the one TASKMAN names (a build of a branch, say), and needs tmux
# 3.2 or newer. Each step prints PASS, FAIL or SKIP (with why); paste the summary back.
set -u

if [ "${1:-}" != "--this-is-a-throwaway-vm" ]; then
  sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'
  echo
  echo "Refusing: pass --this-is-a-throwaway-vm, and run it only on a VM you'll delete." >&2
  exit 2
fi
phase="${2:-}"
case "$phase" in
  before-reboot | after-reboot) ;;
  *)
    echo "Say which part: before-reboot or after-reboot" >&2
    exit 2
    ;;
esac

refuse() {
  echo "Refusing: $*" >&2
  exit 2
}
[ "$(uname -s)" = Linux ] || refuse "this is for Linux."
grep -qi microsoft /proc/version 2>/dev/null && refuse "this is WSL, not a throwaway VM."
[ "$(id -u)" -ne 0 ] || refuse "run it as a normal user, not root."
[ -d /run/systemd/system ] || refuse "this machine doesn't run systemd."
[ -n "${SSH_CONNECTION:-}" ] || refuse "run it from an ssh login, as the service is meant for."
# taskman's own folders, where the service will look: a fresh VM sets none of these.
for var in XDG_STATE_HOME XDG_CONFIG_HOME TASKMAN_CONFIG; do
  [ -z "${!var:-}" ] || refuse "$var is set: a fresh VM doesn't set it."
done
state="$HOME/.local/state/taskman"
config="$HOME/.config/taskman"
record="$HOME/.taskman-vm-check"
if [ "$phase" = before-reboot ] && [ ! -e "$record/linger-before" ]; then
  for used in "$state" "$config"; do
    [ ! -e "$used" ] || refuse "$used exists: this user has used taskman, so this isn't a fresh VM."
  done
fi
[ "$phase" = before-reboot ] || [ -e "$record/linger-before" ] || refuse "run before-reboot first."

printf 'This changes systemd services, lingering and taskman state for %s, and restarts sshd\n' \
  "$USER"
printf 'with sudo. Type "throwaway" if this is a VM you will delete afterwards: '
read -r answer
[ "$answer" = throwaway ] || refuse "not confirmed."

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
command -v tmux >/dev/null || refuse "tmux isn't installed."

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
svc() { systemctl --user "$@"; }
prop() { systemctl --user show taskman.service -p "$1" --value; }
session_up() { svc_tmux has-session -t taskman 2>/dev/null; }
pane_pid() { svc_tmux display-message -p -t taskman '#{pane_pid}' 2>/dev/null; }
# Whether process $1 catches SIGTERM, which taskman does once it has started (after its heartbeat).
catches_term() {
  local caught
  caught=$(awk '/^SigCgt:/ {print $2}' "/proc/$1/status" 2>/dev/null) || return 1
  [ -n "$caught" ] && [ $((0x$caught & 0x4000)) -ne 0 ]
}
# The pane's pid once it's taskman, started (catching SIGTERM) and not $1: a restarted one.
started_pane() {
  local pid
  pid=$(pane_pid) && [ -n "$pid" ] && [ "$pid" != "${1:-}" ] && catches_term "$pid"
}
# The running taskman's pid, other than $1; empty after a minute without one.
taskman_pid() {
  wait_until 60 started_pane "${1:-}" && pane_pid
}
# A session's stub CLI writes its pid here as it starts, with the boot's id: a number from
# another boot, which some other process may have now, never counts. Kept across a run again of
# before-reboot, as install doesn't restart a service that runs.
cli_pid_file="$record/cli.pid"
boot_id=$(cat /proc/sys/kernel/random/boot_id)
# Whether process $1 is the stub CLI: what it runs, not only that the pid is taken.
is_cli() {
  [ "$(tr '\0' ' ' 2>/dev/null <"/proc/$1/cmdline")" = "sleep 1000000 " ]
}
cli_pid() {
  local pid boot
  read -r pid boot 2>/dev/null <"$cli_pid_file" && [ -n "$pid" ] && [ "$boot" = "$boot_id" ] &&
    is_cli "$pid" && echo "$pid"
}
# Whether process $1 has ended: gone, or a zombie its parent hasn't reaped yet.
ended() {
  ! kill -0 "$1" 2>/dev/null || [ "$(cut -d' ' -f3 2>/dev/null <"/proc/$1/stat")" = Z ]
}
in_the_unit() { grep -q '/taskman\.service$' "/proc/$1/cgroup" 2>/dev/null; }
marker="$record/bin"
leaks="TASKMAN_VM_LEAK SSH_CONNECTION SSH_AUTH_SOCK SSH_TTY INVOCATION_ID JOURNAL_STREAM
  MEMORY_PRESSURE_WATCH"
# What a process of the service ($2, named $1) has: its environment, PATH and cgroup.
process_checks() {
  local what="$1" pid="$2" env cgroup procs
  if ! env=$(tr '\0' '\n' <"/proc/$pid/environ"); then
    fail "$what's environment: couldn't read /proc/$pid/environ"
  else
    for var in $leaks; do
      if printf '%s\n' "$env" | grep -q "^$var="; then
        fail "$what's environment has no $var"
      else
        pass "$what's environment has no $var"
      fi
    done
    # A folder only install's recorded PATH has.
    if printf '%s\n' "$env" | sed -n 's/^PATH=//p' | tr ':' '\n' | grep -qxF "$marker"; then
      pass "$what's PATH has the one install recorded"
    else
      fail "$what's PATH has the one install recorded ($marker isn't in it)"
    fi
  fi
  if ! cgroup=$(cat "/proc/$pid/cgroup"); then
    fail "$what's cgroup: couldn't read /proc/$pid/cgroup"
  else
    if printf '%s\n' "$cgroup" | grep -q '/taskman\.service$'; then
      pass "$what is in taskman.service's cgroup"
    else
      fail "$what is in taskman.service's cgroup, not $cgroup"
    fi
  fi
  if ! procs=$(cat "/sys/fs/cgroup$(prop ControlGroup)/cgroup.procs"); then
    fail "systemd lists $what under the unit: couldn't read the unit's cgroup.procs"
  elif printf '%s\n' "$procs" | grep -qx "$pid"; then
    pass "systemd lists $what under the unit"
  else
    fail "systemd lists $what under the unit"
  fi
}
summary() {
  echo
  echo "---- taskman service on $(. /etc/os-release && echo "$PRETTY_NAME"), $(tmux -V)," \
    "systemd $(systemctl --version | awk 'NR==1 {print $2}'), $("$taskman" --version)"
  printf '%s\n' "${results[@]}"
  echo "$passes passed, $fails failed, $skips skipped"
}

if [ "$phase" = before-reboot ]; then
  mkdir -p "$record" "$marker"
  # The first run's, kept if this is run again after a partial run.
  [ -e "$record/linger-before" ] ||
    loginctl show-user "$USER" -p Linger --value >"$record/linger-before"
  # The session's CLI: a stub named claude, found through the PATH install records, which
  # notes its pid and waits.
  cat >"$marker/claude" <<EOF
#!/bin/sh
case "\$*" in *--version*) echo "2.1.0 (Claude Code)"; exit 0 ;; esac
echo "\$\$ \$(cat /proc/sys/kernel/random/boot_id)" > '$cli_pid_file'
exec sleep 1000000
EOF
  chmod 755 "$marker/claude"
  # A scratch project with one ticket, whose session starts with taskman.
  project="$record/project"
  mkdir -p "$project/workplan/todo"
  echo "# VM check" >"$project/workplan/todo/ENG-1-vm-check.md"
  if [ ! -e "$state/tickets.json" ]; then
    mkdir -p "$state"
    printf '%s' "{\"projects\": [{\"name\": \"vm-check\", \"repo\": \"$project\", \"tracker\":
      {\"provider\": \"local\", \"site\": \"workplan\", \"key\": \"ENG\"}}],
      \"tickets\": [{\"key\": \"ENG-1\", \"repo\": \"$project\", \"cwd\": \"$project\"}]}" \
      >"$state/tickets.json"
  fi
  # A variable only this ssh login has, which mustn't reach the service, and a PATH folder only
  # install's recorded PATH has.
  export TASKMAN_VM_LEAK=1
  export PATH="$marker:$PATH"
  check "install" "$taskman" service install
  check "status says running" sh -c "'$taskman' service status | grep -q '^running'"
  check "lingering is on" sh -c "[ \"\$(loginctl show-user '$USER' -p Linger --value)\" = yes ]"
  pid=$(taskman_pid)
  if [ -n "$pid" ]; then
    pass "taskman runs in the service's tmux (pid $pid)"
    process_checks taskman "$pid"
    check "a taskman started by hand points to the service" \
      sh -c "'$taskman' </dev/null 2>&1 | grep -q 'running in the background already'"
  else
    fail "taskman runs in the service's tmux"
    skip "taskman's environment, PATH and cgroup: no taskman to look at"
  fi
  if wait_until 30 cli_pid >/dev/null; then
    cli=$(cli_pid)
    pass "the session's CLI started (pid $cli)"
    process_checks "the session's CLI" "$cli"
  else
    fail "the session's CLI started"
    skip "the CLI's environment, PATH and cgroup: no CLI to look at"
  fi
  summary | tee "$record/before-reboot.txt"
  echo
  echo "Now reboot (sudo reboot), wait a minute, log in over ssh again and run:"
  echo "  $0 --this-is-a-throwaway-vm after-reboot"
  exit $((fails > 0))
fi

# ---- after the reboot ----
check "running after the reboot" sh -c "[ \"\$(systemctl --user show taskman.service \
  -p ActiveState --value)\" = active ]"
# Started before this login, by the clock since boot: with lingering, at boot.
started=$(prop ActiveEnterTimestampMonotonic)
login=$(loginctl show-session "${XDG_SESSION_ID:-}" -p TimestampMonotonic --value 2>/dev/null)
if [ -z "$started" ] || [ "$started" = 0 ] || [ -z "$login" ] || [ "$login" = 0 ]; then
  skip "it started before this login: couldn't read the times (service '$started', login '$login')"
elif [ "$started" -lt "$login" ]; then
  pass "it started before this login, with nobody logged in"
else
  fail "it started before this login (service at ${started}us since boot, login at ${login}us)"
fi
pid=$(taskman_pid)
if [ -n "$pid" ]; then pass "taskman runs (pid $pid)"; else fail "taskman runs"; fi
cli=""
if wait_until 30 cli_pid >/dev/null; then
  cli=$(cli_pid)
  pass "the session's CLI runs (pid $cli)"
  check "the session's CLI is in taskman.service's cgroup" in_the_unit "$cli"
else
  fail "the session's CLI runs"
  skip "the session's CLI's cgroup: no CLI to look at"
fi

echo "Restarting sshd; this ssh session stays."
if sudo systemctl restart ssh 2>/dev/null || sudo systemctl restart sshd; then
  pass "sshd restarted"
  sleep 3
  if [ -n "$pid" ]; then
    check "taskman survives an sshd restart" sh -c "[ \"\$(tmux -L '$tmux_name' display-message -p \
      -t taskman '#{pane_pid}')\" = '$pid' ] && kill -0 $pid"
  else
    skip "taskman survives an sshd restart: it wasn't running"
  fi
  if [ -n "$cli" ]; then
    check "the session's CLI survives an sshd restart" is_cli "$cli"
  else
    skip "the session's CLI survives an sshd restart: it wasn't running"
  fi
else
  fail "sshd restarted"
  skip "taskman and its CLI survive an sshd restart: sshd didn't restart"
fi

t0=$SECONDS
if svc stop taskman.service; then
  took=$((SECONDS - t0))
  check "a stop takes under 45s (took ${took}s)" test "$took" -lt 45
  check "the stop left no heartbeat" test ! -e "$state/inbox/alive"
  if ! command -v python3 >/dev/null; then
    skip "tickets.json is saved whole: no python3 to read it"
  else
    check "tickets.json is saved whole" \
      python3 -c "import json,sys; json.load(open(sys.argv[1]))" "$state/tickets.json"
  fi
  check "no tmux server is left" sh -c "! tmux -L '$tmux_name' list-sessions 2>/dev/null"
  if [ -n "$cli" ]; then
    cli_ended() { ! is_cli "$cli"; }
    check "the session's CLI ended with it" cli_ended
  else
    skip "the session's CLI ended with it: it wasn't running"
  fi
else
  fail "systemctl --user stop taskman"
  skip "the stop's time, heartbeat, tickets.json, tmux server and CLI: the stop failed"
fi

svc reset-failed taskman.service 2>/dev/null
check "a start" svc start taskman.service
pid=$(taskman_pid)
if [ -z "$pid" ]; then
  fail "taskman started"
else
  kill -9 "$pid"
  check "a killed taskman is started again" wait_until 30 started_pane "$pid"
fi

pid=$(taskman_pid)
if [ -z "$pid" ]; then
  skip "a SIGTERM from outside the service: no taskman to signal"
else
  # It catches SIGTERM by now (taskman_pid): it saves and quits, which isn't the dialog's quit.
  cursor=$(journalctl --user -u taskman -n 0 --show-cursor -q 2>/dev/null |
    sed -n 's/^-- cursor: //p')
  # The shutdown always saves, and a save renames a new file over tickets.json: a new file once
  # taskman has ended says the save ran. A file is told by its inode and its time to the
  # nanosecond, as a filesystem may give a freed inode to the next file (after two saves, say). A
  # panic in the save, on taskman's main thread, goes to the pane, not panics.log, which has only
  # other threads' (a session's reader, say). Both are read before the service starts taskman
  # again (RestartSec), so nothing the next one does counts.
  file_id() { stat -c '%i %y' "$state/tickets.json" 2>/dev/null; }
  before=$(file_id)
  panics=$(wc -c 2>/dev/null <"$state/panics.log" || echo 0)
  kill -TERM "$pid"
  if wait_until 30 ended "$pid"; then
    after=$(file_id)
    if [ -z "$before" ]; then
      skip "taskman saved and quit on SIGTERM: there was no tickets.json before"
    elif [ -z "$after" ]; then
      fail "taskman saved and quit on SIGTERM: tickets.json is gone"
    else
      check "taskman saved and quit on SIGTERM" test "$after" != "$before"
    fi
    check "the SIGTERM's shutdown wrote no panic in panics.log" \
      test "$(wc -c 2>/dev/null <"$state/panics.log" || echo 0)" -eq "$panics"
  else
    fail "taskman ended on SIGTERM"
    skip "the SIGTERM's save and panics.log: taskman didn't end"
  fi
  check "a SIGTERM from outside the service is a failure, started again" \
    wait_until 30 started_pane "$pid"
  # How it ended, as the supervisor told the journal. taskman's shutdown removes the heartbeat
  # first, so it says "without saying why"; killed outright, it leaves it ("crashed or was
  # killed"). The first line after the cursor is the ending's.
  said=""
  [ -n "$cursor" ] &&
    said=$(journalctl --user -u taskman --after-cursor "$cursor" -o cat 2>/dev/null |
      grep 'taskman service:')
  if [ -z "$said" ]; then
    skip "taskman quit on SIGTERM, not killed: no line from it in journalctl --user -u taskman"
  elif printf '%s\n' "$said" | grep -q 'ended without saying why'; then
    pass "taskman quit on SIGTERM, not killed"
  else
    fail "taskman quit on SIGTERM, not killed: the journal says: $(printf '%s\n' "$said" |
      head -n1)"
  fi
fi

# Whether systemd gave up starting it. An auto-restart refused at the limit leaves the unit failed
# with the crash's own result (systemd keeps a unit's first failure) and as many
# restarts as starts are allowed; start-limit-hit is what a start by hand the limit refuses says.
# The rule taskman service status uses, for the limit the unit sets.
gave_up() {
  [ "$(prop ActiveState)" = failed ] && {
    [ "$(prop Result)" = start-limit-hit ] ||
      [ "$(prop NRestarts)" -ge "$(prop StartLimitBurst)" ] 2>/dev/null
  }
}
kills=0
while ! gave_up && [ $kills -lt 10 ]; do
  pid=$(taskman_pid) || break
  kill -9 "$pid"
  kills=$((kills + 1))
  restarted_or_given_up() { gave_up || started_pane "$pid"; }
  wait_until 30 restarted_or_given_up
done
# Its restarts, not this loop's kills: the checks before it crashed it too.
check "systemd gives up after repeated crashes ($(prop NRestarts) restarts, limit \
$(prop StartLimitBurst))" gave_up
# The whole line, so real systemd's limit is seen read through: the unit sets 5 in 10min.
check "status says why" \
  sh -c "'$taskman' service status | grep -q 'started 5 times in 10 minutes, so systemd stopped'"

# taskman attach needs a terminal: a detached tmux of the user's own gives it one, with TMUX
# emptied, as attach refuses inside another tmux.
tmux new-session -d -s vm-check-attach "TMUX= '$taskman' attach"
check "taskman attach starts it again" wait_until 60 session_up
pid=$(taskman_pid)
if [ -z "$pid" ]; then
  fail "taskman runs after attach"
  skip "a quit: no taskman to quit"
else
  svc_tmux send-keys -t taskman C-a q
  dialog() { svc_tmux capture-pane -p -t taskman | grep -q 'Quit taskman?'; }
  if wait_until 20 dialog; then
    svc_tmux send-keys -t taskman Enter
    inactive() { [ "$(prop ActiveState)" = inactive ]; }
    check "a quit stops the service" wait_until 45 inactive
    sleep 15
    check "and it stays stopped" inactive
  else
    fail "the quit dialog opened"
  fi
fi
tmux kill-session -t vm-check-attach 2>/dev/null

check "service uninstall" "$taskman" service uninstall
check "the unit is gone" test ! -e "$HOME/.config/systemd/user/taskman.service"
before=$(cat "$record/linger-before")
check "lingering is as it was before install ($before)" \
  sh -c "[ \"\$(loginctl show-user '$USER' -p Linger --value)\" = '$before' ]"
summary | tee "$record/after-reboot.txt"
exit $((fails > 0))
