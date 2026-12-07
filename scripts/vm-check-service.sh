#!/usr/bin/env bash
# FOR A THROWAWAY LINUX VM ONLY. Never run this on a machine you use.
#
# Checks `taskman service` against a real systemd: it installs the service, turns lingering on,
# reboots the machine (you do), restarts sshd, stops, kills and restarts taskman until systemd
# gives up on it, and uninstalls it. That changes your user's systemd services and lingering, and
# restarts sshd. Run it on a fresh VM you'll delete afterwards (Ubuntu 24.04, Debian 12), as a
# normal user with sudo, logged in over ssh, never as root.
#
#   scripts/vm-check-service.sh --this-is-a-throwaway-vm before-reboot
#   sudo reboot, log in over ssh again, then:
#   scripts/vm-check-service.sh --this-is-a-throwaway-vm after-reboot
#
# It uses the taskman on PATH, or the one TASKMAN names (a build of a branch, say), and needs tmux
# 3.2 or newer. Each step prints PASS or FAIL; paste the summary back.
set -u

if [ "${1:-}" != "--this-is-a-throwaway-vm" ]; then
  sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'
  echo
  echo "Refusing: pass --this-is-a-throwaway-vm, and run it only on a VM you'll delete." >&2
  exit 2
fi
phase="${2:-}"
case "$phase" in
  before-reboot | after-reboot) ;;
  *) echo "Say which part: before-reboot or after-reboot" >&2; exit 2 ;;
esac

refuse() { echo "Refusing: $*" >&2; exit 2; }
[ "$(uname -s)" = Linux ] || refuse "this is for Linux."
grep -qi microsoft /proc/version 2>/dev/null && refuse "this is WSL, not a throwaway VM."
[ "$(id -u)" -ne 0 ] || refuse "run it as a normal user, not root."
[ -d /run/systemd/system ] || refuse "this machine doesn't run systemd."
[ -n "${SSH_CONNECTION:-}" ] || refuse "run it from an ssh login, as the service is meant to be used."
state="$HOME/.local/state/taskman"
record="$HOME/.taskman-vm-check"
if [ "$phase" = before-reboot ] && [ -e "$state/tickets.json" ]; then
  refuse "$state/tickets.json exists: this user has used taskman, so this isn't a fresh VM."
fi

printf 'This changes systemd services and lingering for %s, and restarts sshd.\n' "$USER"
printf 'Type "throwaway" if this is a VM you will delete afterwards: '
read -r answer
[ "$answer" = throwaway ] || refuse "not confirmed."

taskman="${TASKMAN:-$(command -v taskman || true)}"
[ -x "$taskman" ] || refuse "no taskman on PATH; install it, or set TASKMAN to a binary."
command -v tmux >/dev/null || refuse "tmux isn't installed."

passes=0
fails=0
results=()
pass() { passes=$((passes + 1)); results+=("PASS $*"); echo "PASS $*"; }
fail() { fails=$((fails + 1)); results+=("FAIL $*"); echo "FAIL $*"; }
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
session_up() { tmux -L taskman has-session -t taskman 2>/dev/null; }
pane_pid() { tmux -L taskman display-message -p -t taskman '#{pane_pid}' 2>/dev/null; }
# The running taskman's pid, once its session is up and taskman has its heartbeat.
taskman_pid() {
  wait_until 60 session_up || return 1
  wait_until 30 test -e "$state/inbox/alive" || return 1
  pane_pid
}
summary() {
  echo
  echo "---- taskman service on $(. /etc/os-release && echo "$PRETTY_NAME"), $(tmux -V), \
systemd $(systemctl --version | awk 'NR==1 {print $2}'), $("$taskman" --version)"
  printf '%s\n' "${results[@]}"
  echo "$passes passed, $fails failed"
}

if [ "$phase" = before-reboot ]; then
  mkdir -p "$record"
  loginctl show-user "$USER" -p Linger --value >"$record/linger-before"
  # A variable only this ssh login has, which mustn't reach taskman.
  export TASKMAN_VM_LEAK=1
  check "install" "$taskman" service install
  check "status says running" sh -c "'$taskman' service status | grep -q '^running'"
  check "lingering is on" sh -c "[ \"\$(loginctl show-user '$USER' -p Linger --value)\" = yes ]"
  pid=$(taskman_pid)
  if [ -n "$pid" ]; then
    pass "taskman runs in the service's tmux (pid $pid)"
    for var in TASKMAN_VM_LEAK SSH_CONNECTION SSH_AUTH_SOCK SSH_TTY INVOCATION_ID JOURNAL_STREAM \
      MEMORY_PRESSURE_WATCH; do
      check "taskman's environment has no $var" \
        sh -c "! tr '\\0' '\\n' </proc/$pid/environ | grep -q '^$var='"
    done
    first=${PATH%%:*}
    check "taskman's PATH starts with install's ($first)" \
      sh -c "tr '\\0' '\\n' </proc/$pid/environ | grep -q '^PATH=$first'"
    check "taskman is in taskman.service's cgroup" grep -q '/taskman.service$' "/proc/$pid/cgroup"
    check "no tmux-spawn scope took it" sh -c "! grep -q tmux-spawn /proc/$pid/cgroup"
    check "systemctl --user status lists it under the unit" \
      sh -c "systemctl --user status taskman.service | grep -Eq '[^0-9]$pid '"
    check "a taskman started by hand points to the service" \
      sh -c "'$taskman' </dev/null 2>&1 | grep -q 'running in the background already'"
    echo "$pid" >"$record/pid-before-reboot"
  else
    fail "taskman runs in the service's tmux"
  fi
  summary | tee "$record/before-reboot.txt"
  echo
  echo "Now reboot (sudo reboot), wait a minute, log in over ssh again and run:"
  echo "  $0 --this-is-a-throwaway-vm after-reboot"
  exit $((fails > 0))
fi

# ---- after the reboot ----
[ -e "$record/linger-before" ] || refuse "run before-reboot first."
check "running after the reboot" sh -c "[ \"\$(systemctl --user show taskman.service -p ActiveState --value)\" = active ]"
started=$(date -d "$(prop ActiveEnterTimestamp)" +%s 2>/dev/null || echo 0)
login=$(date -d "$(loginctl show-session "${XDG_SESSION_ID:-}" -p Timestamp --value 2>/dev/null)" +%s 2>/dev/null || echo 0)
if [ "$started" -gt 0 ] && [ "$login" -gt 0 ] && [ "$started" -le "$login" ]; then
  pass "it started before this login, with nobody logged in"
else
  fail "it started before this login (service $started, login $login)"
fi
pid=$(taskman_pid)
[ -n "$pid" ] && pass "taskman runs (pid $pid)" || fail "taskman runs"

echo "Restarting sshd; this ssh session stays."
sudo systemctl restart ssh 2>/dev/null || sudo systemctl restart sshd
sleep 3
check "taskman survives an sshd restart" sh -c "[ \"\$(tmux -L taskman display-message -p -t taskman '#{pane_pid}')\" = '$pid' ] && kill -0 $pid"

t0=$SECONDS
svc stop taskman.service
check "a stop takes under 45s (took $((SECONDS - t0))s)" test $((SECONDS - t0)) -lt 45
check "the stop left no heartbeat" test ! -e "$state/inbox/alive"
if [ -e "$state/tickets.json" ]; then
  check "tickets.json is whole" python3 -c "import json,sys; json.load(open(sys.argv[1]))" "$state/tickets.json"
fi
check "no tmux server is left" sh -c "! tmux -L taskman list-sessions 2>/dev/null"

svc reset-failed taskman.service 2>/dev/null
svc start taskman.service
pid=$(taskman_pid)
kill -9 "$pid"
check "a killed taskman is started again" wait_until 30 sh -c "p=\$(tmux -L taskman display-message -p -t taskman '#{pane_pid}' 2>/dev/null) && [ -n \"\$p\" ] && [ \"\$p\" != $pid ]"

pid=$(taskman_pid)
kill -TERM "$pid"
check "a SIGTERM from outside the service is a failure, started again" \
  wait_until 30 sh -c "p=\$(tmux -L taskman display-message -p -t taskman '#{pane_pid}' 2>/dev/null) && [ -n \"\$p\" ] && [ \"\$p\" != $pid ]"

kills=0
while [ "$(prop Result)" != start-limit-hit ] && [ $kills -lt 10 ]; do
  pid=$(taskman_pid) || break
  kill -9 "$pid"
  kills=$((kills + 1))
  wait_until 30 sh -c "[ \"\$(systemctl --user show taskman.service -p Result --value)\" = start-limit-hit ] || { p=\$(tmux -L taskman display-message -p -t taskman '#{pane_pid}' 2>/dev/null) && [ -n \"\$p\" ] && [ \"\$p\" != $pid ]; }"
done
check "systemd gives up after repeated crashes ($kills kills)" sh -c "[ \"\$(systemctl --user show taskman.service -p Result --value)\" = start-limit-hit ]"
check "status says why" sh -c "'$taskman' service status | grep -q 'started 5 times'"

# taskman attach needs a terminal: a detached tmux of the user's own gives it one.
tmux new-session -d -s vm-check-attach "'$taskman' attach"
check "taskman attach starts it again" wait_until 60 session_up
pid=$(taskman_pid)
tmux kill-session -t vm-check-attach 2>/dev/null

tmux -L taskman send-keys -t taskman C-a q
if wait_until 20 sh -c "tmux -L taskman capture-pane -p -t taskman | grep -q 'Quit taskman?'"; then
  tmux -L taskman send-keys -t taskman Enter
  check "a quit stops the service" wait_until 45 sh -c "[ \"\$(systemctl --user show taskman.service -p ActiveState --value)\" = inactive ]"
  sleep 15
  check "and it stays stopped" sh -c "[ \"\$(systemctl --user show taskman.service -p ActiveState --value)\" = inactive ]"
else
  fail "the quit dialog opened"
fi

check "service uninstall" "$taskman" service uninstall
check "the unit is gone" test ! -e "$HOME/.config/systemd/user/taskman.service"
check "lingering is as it was before install ($(cat "$record/linger-before"))" \
  sh -c "[ \"\$(loginctl show-user '$USER' -p Linger --value)\" = '$(cat "$record/linger-before")' ]"
summary | tee "$record/after-reboot.txt"
exit $((fails > 0))
