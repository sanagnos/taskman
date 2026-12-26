#!/bin/bash
# Lends this Mac's microphone and speakers to a remote Linux box over SSH.
# Run on the Mac. README.md has the steps; undo.sh takes everything away again.
#
#   setup.sh check SSH-ARGS...   look at the box, change nothing (SSH-ARGS: what you'd type after `ssh`)
#   setup.sh mac                 install PulseAudio: with Homebrew if that's in its standard folder, or
#                                (always with `mac separate`) with a copy of its own in ~/.voice-test
#   setup.sh box SSH-ARGS...     install the sound tools on the box and write its settings
#   setup.sh open                lend the microphone and speakers, until ctrl+c or an hour is up
#   setup.sh try                 (second terminal) record 5 seconds on the box and play them back
#   setup.sh shell               (second terminal) a shell on the box, set up for claude or codex
#   setup.sh codex-fix           optional: a corrected copy of the box's sound plugin, for Codex
set -euo pipefail
umask 077

. "$(dirname "$0")/common.sh"
MARK=made-by-voice-test
LIMIT=${VOICE_TEST_SECONDS:-3600}
SSH_OPTS=(-o ControlMaster=no -o ControlPath=none -o ForwardAgent=no -o ForwardX11=no -o ConnectTimeout=15)

own_folder() {
    if [ -e "$D" ] && [ ! -f "$D/$MARK" ]; then
        die "$D exists and isn't from these scripts. Move it away first."
    fi
    mkdir -p "$D"
    chmod 700 "$D"
    : > "$D/$MARK"
}

ask() {
    local a
    printf '%s [y/N] ' "$1"
    read -r a || a=
    case $a in y | Y | yes) ;; *) die "nothing more was done." ;; esac
}

box_args() {
    [ -f "$D/ssh-args" ] || die "run \`setup.sh box\` first."
    BOX=()
    while IFS= read -r line; do BOX+=("$line"); done < "$D/ssh-args"
}

on_box() { ssh "${SSH_OPTS[@]}" "${BOX[@]}" "$@"; }
on_box_tty() { ssh -t "${SSH_OPTS[@]}" "${BOX[@]}" "$@"; }

check() {
    [ $# -gt 0 ] || die "say how you reach the box, as you'd type it after \`ssh\`."
    BOX=("$@")
    on_box 'sh -s' <<'BOX_END'
echo "System:       $(. /etc/os-release 2>/dev/null; echo "${PRETTY_NAME:-unknown}"), $(uname -m)"
echo "Installer:    $(command -v apt-get || echo 'no apt-get: setup.sh box will not work here')"
if [ "$(id -u)" = 0 ]; then echo "Admin rights: root"
elif sudo -n true 2>/dev/null; then echo "Admin rights: sudo, no password"
else echo "Admin rights: sudo with a password, or none"; fi
for c in pactl arecord rec pulseaudio pipewire claude codex; do
    echo "$c: $(command -v $c || echo 'not found')"
done
for f in .asoundrc .config/pulse/client.conf .voice-test; do
    if [ -e "$HOME/$f" ]; then echo "~/$f: exists"; else echo "~/$f: none"; fi
done
echo "Sound cards:  $(cat /proc/asound/cards 2>/dev/null || echo 'none (no /proc/asound)')"
echo "Forwarding settings that can be read (none listed: the defaults, which allow it):"
grep -hiE '^[[:space:]]*(AllowTcpForwarding|AllowStreamLocalForwarding|DisableForwarding|PermitListen)' \
    /etc/ssh/sshd_config /etc/ssh/sshd_config.d/*.conf 2>/dev/null || true
BOX_END
}

mac() {
    [ "$(uname)" = Darwin ] || die "run this on the Mac."
    if [ -x "$BREW/bin/pulseaudio" ]; then say "PulseAudio is already set up, in $BREW."; return; fi
    xcode-select -p > /dev/null 2>&1 || die "Apple's command line tools are missing (xcode-select --install)."
    # Homebrew has ready-made packages for its standard folder only. In any other it would compile
    # them among the user's own, so a separate copy is as quick there and easier to undo.
    local std=/usr/local
    [ "$(uname -m)" != arm64 ] || std=/opt/homebrew
    if [ -x "$std/bin/brew" ] && [ "${1:-}" != separate ] && [ ! -e "$D/homebrew" ]; then
        mac_standard "$std"
    else
        mac_separate
    fi
    [ -x "$BREW/bin/pulseaudio" ] || die "the install ended without a pulseaudio program."
    say "Done. Nothing is running yet."
}

mac_standard() { # HOMEBREW'S FOLDER
    if [ -x "$1/bin/pulseaudio" ]; then
        say "Homebrew already has PulseAudio, so that's used. undo.sh will leave it."
        own_folder
        printf '%s\n' "$1" > "$D/brew-prefix"
        BREW=$1
        return
    fi
    say "This installs PulseAudio with your Homebrew, in $1. Homebrew says:"
    "$1/bin/brew" install --dry-run --formula pulseaudio
    say "undo.sh removes what this adds, but can't take back an upgrade of a package you already have."
    say "For a separate copy that leaves your Homebrew alone, but takes longer: setup.sh mac separate"
    ask "Go ahead?"
    own_folder
    # Kept from the first try, in case one is cut off.
    [ -f "$D/brew-before" ] || "$1/bin/brew" list --formula -1 | LC_ALL=C sort > "$D/brew-before.new"
    [ -f "$D/brew-before" ] || mv "$D/brew-before.new" "$D/brew-before"
    [ -e "$1/etc/pulse" ] || : > "$D/no-brew-etc-pulse"
    printf '%s\n' "$1" > "$D/brew-prefix"
    BREW=$1
    HOMEBREW_NO_ASK=1 HOMEBREW_NO_INSTALL_CLEANUP=1 "$1/bin/brew" install --formula pulseaudio ||
        { brew_added; die "Homebrew couldn't install PulseAudio. Run this again, or undo.sh to remove what it added."; }
    brew_added
}

brew_added() { "$BREW/bin/brew" list --formula -1 | LC_ALL=C sort | LC_ALL=C comm -13 "$D/brew-before" - > "$D/brew-added"; }

mac_separate() {
    say "This downloads a separate copy of Homebrew into $D and builds PulseAudio there."
    say "Your own Homebrew isn't touched. PulseAudio and all it needs are compiled here, which may take a long time."
    say "Leave this window and the Mac's lid open until it says Done."
    ask "Go ahead?"
    own_folder
    mkdir -p "$D/brew-cache" "$D/brew-logs" "$D/brew-temp"
    [ -x "$BREW/bin/brew" ] || git clone --depth 1 https://github.com/Homebrew/brew "$BREW"
    # caffeinate: a Mac that goes to sleep by itself stops the build.
    env -u HOMEBREW_PREFIX -u HOMEBREW_CELLAR -u HOMEBREW_REPOSITORY \
        PATH="$BREW/bin:/usr/bin:/bin:/usr/sbin:/sbin" \
        HOMEBREW_CACHE="$D/brew-cache" HOMEBREW_LOGS="$D/brew-logs" HOMEBREW_TEMP="$D/brew-temp" \
        HOMEBREW_NO_ANALYTICS=1 HOMEBREW_NO_ENV_HINTS=1 \
        caffeinate -i "$BREW/bin/brew" install pulseaudio
}

box() {
    [ $# -gt 0 ] || die "say how you reach the box, as you'd type it after \`ssh\`."
    BOX=("$@")
    # One box at a time: undo reaches only the one saved here.
    if [ -f "$D/ssh-args" ] && ! printf '%s\n' "$@" | cmp -s - "$D/ssh-args"; then
        die "this is already set up on another box ($(tr '\n' ' ' < "$D/ssh-args")). Run \`undo.sh box\` first."
    fi
    own_folder
    on_box 'sh -c "umask 077; d=\$HOME/.voice-test; if [ -e \$d ] && [ ! -f \$d/made-by-voice-test ]; then echo \"~/.voice-test on the box is not from these scripts\" >&2; exit 1; fi; mkdir -p \$d && : > \$d/made-by-voice-test && cat > \$d/setup-box.sh"' <<'BOX_END'
set -eu
umask 077
d=${HOME:?}/.voice-test
s=; [ "$(id -u)" = 0 ] || s=sudo
native=$(dpkg --print-architecture)
# Names as name:architecture, so that apt's and dpkg's compare. Half-installed ones count.
named() { sed "s/:all\$//; /:/!s/\$/:$native/" | LC_ALL=C sort -u; }
installed() { dpkg-query -W -f '${db:Status-Abbrev} ${Package}:${Architecture}\n' | sed -n '/^.[nc]/!s/^.* //p' | named; }
# Keeps in packages-added only what's installed now.
trim() {
    [ -f "$d/packages-added" ] || return 0
    installed | LC_ALL=C comm -12 "$d/packages-added" - > "$d/packages-added.new"
    mv "$d/packages-added.new" "$d/packages-added"
}

command -v apt-get > /dev/null || { echo "Stopped: this box has no apt-get." >&2; exit 1; }
if [ -e "$HOME/.asoundrc" ] && ! cmp -s "$HOME/.asoundrc" "$d/asoundrc"; then
    echo "Stopped: ~/.asoundrc exists already. Nothing was installed." >&2; exit 1
fi

# ~/.asoundrc would take the default sound device from the box's own sound until undo.
if grep -Eq '^ *[0-9]+ \[' /proc/asound/cards 2>/dev/null; then
    echo "Stopped: this box has a sound card of its own, and setting this up would take its default sound away. Nothing was installed." >&2; exit 1
fi

want="pulseaudio-utils alsa-utils sox libsox-fmt-pulse libasound2-plugins"
# apt with the usual umask: under 077, files packages make could be unreadable to the box's services.
(umask 022; $s apt-get update)
plan=$(LC_ALL=C apt-get -s install --no-install-recommends $want)
# Undo can remove what's new, but can't bring back an older version.
if printf '%s\n' "$plan" | grep -Eq '^(Remv |Inst [^ ]+ \[)'; then
    printf '%s\n' "$plan" | grep -E '^(Remv |Inst [^ ]+ \[)'
    echo "Stopped: this would change or remove packages the box already has (above). Nothing was installed." >&2
    exit 1
fi
trim
if printf '%s\n' "$plan" | grep -q '^Inst '; then
    printf '%s\n' "$plan" | sed -n 's/^Inst \([^ ]*\).*/  \1/p'
    printf 'Install these new packages on the box? [y/N] '
    read -r a || a=
    case $a in y | Y | yes) ;; *) echo "Nothing was installed."; exit 1 ;; esac
    # Only what apt says it will add, saved first in case the install is cut off.
    { cat "$d/packages-added" 2>/dev/null || true; printf '%s\n' "$plan" | sed -n 's/^Inst \([^ ]*\).*/\1/p'; } |
        named > "$d/packages-added.new"
    mv "$d/packages-added.new" "$d/packages-added"
    r=0
    (umask 022; $s apt-get install -y --no-install-recommends $want) || r=$?
    trim
    [ "$r" = 0 ] || { echo "Stopped: the install failed (above). undo.sh removes what it did install." >&2; exit 1; }
fi

# A program that looks for sound outside `setup.sh shell` makes PulseAudio's own folder: undo removes
# it if it wasn't there before.
if [ ! -e "$HOME/.config/pulse" ]; then : > "$d/no-pulse-folder"; fi
if grep -qs '"voice"' "$HOME/.claude/settings.json"; then : > "$d/had-voice-setting"; fi

cat > "$d/client.conf" <<'END'
autospawn = no
enable-shm = no
enable-memfd = no
END
cat > "$d/env" <<END
export PULSE_SERVER='unix:$d/pulse.sock'
export PULSE_COOKIE='$d/cookie'
export PULSE_CLIENTCONFIG='$d/client.conf'
export AUDIODRIVER=pulseaudio
END
cat > "$d/asoundrc" <<'END'
# Written by taskman's contrib/remote-voice/setup.sh; its undo.sh removes this file.
pcm.!default { type pulse }
ctl.!default { type pulse }
END
cp "$d/asoundrc" "$HOME/.asoundrc"
cat > "$d/shell.sh" <<'END'
. "$HOME/.voice-test/env"
echo "This shell can use the Mac's microphone and speakers while \`setup.sh open\` runs."
exec "${SHELL:-/bin/sh}" -l
END
cat > "$d/try.sh" <<'END'
. "$HOME/.voice-test/env"
f=$HOME/.voice-test/try.wav
trap 'rm -f "$f"' EXIT
echo "Speak now: recording 5 seconds..."
arecord -q -d 5 -f S16_LE -r 16000 -c 1 "$f" || { echo "arecord failed (message above)."; exit 1; }
echo "Playing it back on the Mac..."
aplay -q "$f" || { echo "aplay failed (message above)."; exit 1; }
if rec -q -n trim 0 1; then echo "SoX can record too."; else echo "SoX can't record (message above)."; fi
echo "Did you hear yourself? The recording is deleted now."
END
echo "The box is ready. Nothing is open yet."
BOX_END
    printf '%s\n' "${BOX[@]}" > "$D/ssh-args"
    on_box_tty 'sh ~/.voice-test/setup-box.sh'
}

pulse=
tunnel=
recorder=
watcher=
box_open=
close() {
    # Ignored, not reset: a second ctrl+c would end this before the microphone is closed.
    trap '' INT TERM HUP
    trap - EXIT
    local gone=1
    [ -z "$watcher" ] || kill -KILL "$watcher" 2> /dev/null || true
    stop_leftovers || gone=
    rm -f "${D:?}/cookie" "${D:?}/wrong-cookie" "${D:?}/level.raw"
    if [ -n "$box_open" ]; then
        ssh -o ServerAliveInterval=5 -o ServerAliveCountMax=2 "${SSH_OPTS[@]}" "${BOX[@]}" \
            'sh -c "rm -f \$HOME/.voice-test/pulse.sock \$HOME/.voice-test/cookie"' < /dev/null 2> /dev/null ||
            say "Couldn't clear the used key from the box. The next opening makes a new one; undo.sh deletes it."
    fi
    rm -f "${D:?}/open.pid"
    if [ -n "$gone" ]; then
        say "Closed: the box can no longer use the microphone or speakers."
    else
        say "NOT CLOSED: the microphone may still be open. Still running (process id, name):"
        leftovers
        say "End each with: kill -9 ID"
        exit 1
    fi
}

mac_pulse() { # KEY-FILE COMMAND...: a PulseAudio command on this Mac
    local key=$1 tool=$2
    shift 2
    PULSE_SERVER="tcp:127.0.0.1:$PORT" PULSE_COOKIE="$key" XDG_CONFIG_HOME="$D/config" \
        PULSE_RUNTIME_PATH="$D/run" PULSE_STATE_PATH="$D/state" "$BREW/bin/$tool" "$@"
}

hears_something() { # a denied microphone records pure zeros
    # Not through mac_pulse: in the background that's a subshell, and stopping it would leave the
    # recorder running.
    PULSE_SERVER="tcp:127.0.0.1:$PORT" PULSE_COOKIE="$D/cookie" XDG_CONFIG_HOME="$D/config" \
        PULSE_RUNTIME_PATH="$D/run" PULSE_STATE_PATH="$D/state" \
        "$BREW/bin/parecord" --raw --format=s16le --rate=16000 --channels=1 > "$D/level.raw" 2> /dev/null &
    recorder=$!
    sleep 4
    kill "$recorder" 2> /dev/null || true
    wait "$recorder" 2> /dev/null || true
    recorder=
    local n
    n=$(LC_ALL=C tr -d '\000' < "$D/level.raw" | wc -c)
    rm -f "${D:?}/level.raw"
    [ "$n" -gt 0 ]
}

open_it() {
    box_args
    [ -x "$BREW/bin/pulseaudio" ] || die "run \`setup.sh mac\` first."
    if is_open; then die "it's already open in another terminal."; fi
    clear_leftovers
    if /usr/sbin/lsof -nP -iTCP:$PORT -sTCP:LISTEN > /dev/null 2>&1; then
        die "another program on this Mac uses port $PORT."
    fi
    trap close EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM HUP
    echo $$ > "$D/open.pid"
    # If this script is killed outright, it can't close: this does.
    (
        trap '' INT HUP
        while is_open; do sleep 2; done
        stop_leftovers
    ) > /dev/null 2>&1 < /dev/null &
    # disown: or bash prints a job's whole command when it's killed.
    watcher=$!
    disown
    mkdir -p "$D/run" "$D/state" "$D/config"
    # A new key each time, so one that leaked is worth nothing later.
    head -c 256 /dev/urandom > "$D/cookie"
    head -c 256 /dev/urandom > "$D/wrong-cookie"
    cat > "$D/mac.pa" <<END
load-module module-coreaudio-detect
load-module module-native-protocol-tcp listen=127.0.0.1 port=$PORT auth-cookie=$D/cookie
END
    # A child of this terminal, not a service: macOS then asks about the terminal's microphone.
    # No module loading once started: a program on the box could otherwise open the microphone wider.
    XDG_CONFIG_HOME="$D/config" PULSE_RUNTIME_PATH="$D/run" PULSE_STATE_PATH="$D/state" \
        "$BREW/bin/pulseaudio" -n -F "$D/mac.pa" --daemonize=no --use-pid-file=no \
        --exit-idle-time=-1 --disable-shm=yes --disallow-module-loading=yes --disallow-exit=yes \
        --log-level=debug --log-target=stderr > "$D/pulseaudio.log" 2>&1 &
    pulse=$!
    local i ok= r=0
    say "Starting the Mac's sound server (up to 30 seconds). Allow the microphone if macOS asks."
    # It answers only once it has opened every sound device, which a question from macOS can hold up.
    SECONDS=0
    while [ "$SECONDS" -lt 30 ]; do
        kill -0 "$pulse" 2> /dev/null || break
        if mac_pulse "$D/cookie" pactl info > /dev/null 2> "$D/pactl.log"; then ok=1; break; fi
        sleep 1
    done
    if [ -z "$ok" ]; then
        tail -15 "$D/pulseaudio.log" >&2
        if kill -0 "$pulse" 2> /dev/null; then
            die "PulseAudio runs but didn't answer in 30 seconds. pactl said: $(tail -1 "$D/pactl.log"). Whole log: $D/pulseaudio.log"
        fi
        wait "$pulse" || r=$?
        die "PulseAudio ended by itself after $SECONDS seconds, with status $r. Whole log: $D/pulseaudio.log"
    fi
    disown "$pulse"
    if mac_pulse "$D/wrong-cookie" pactl info > /dev/null 2>&1; then
        die "PulseAudio let in a wrong key. Nothing was opened to the box."
    fi
    say "The Mac's sound server runs, and refuses a wrong key."
    say "Microphone: $(mac_pulse "$D/cookie" pactl get-default-source)"
    say "Speakers:   $(mac_pulse "$D/cookie" pactl get-default-sink)"

    say "Say something for 4 seconds. If macOS asks about the microphone, allow it."
    hears_something || { say "Only silence. Once more: speak for 4 seconds."; hears_something; } ||
        die "macOS gives only silence. See System Settings, Privacy & Security, Microphone: your terminal must be on."
    say "The Mac hears you."

    local home
    box_open=1
    home=$(on_box 'sh -c "umask 077; cd \$HOME/.voice-test && rm -f pulse.sock && cat > cookie && echo voice-test-home=\$HOME"' < "$D/cookie" |
        sed -n 's/^voice-test-home=//p') || die "couldn't reach the box, or \`setup.sh box\` hasn't run."
    [ -n "$home" ] || die "the box didn't answer as expected."
    ssh -N -T "${SSH_OPTS[@]}" -o ExitOnForwardFailure=yes -o ServerAliveInterval=15 -o ServerAliveCountMax=3 \
        -R "$home/.voice-test/pulse.sock:127.0.0.1:$PORT" "${BOX[@]}" < /dev/null &
    tunnel=$!
    disown
    ok=
    for i in 1 2 3 4 5 6 7 8 9 10; do
        kill -0 "$tunnel" 2> /dev/null || die "the box refused the tunnel (ssh's message is above)."
        if on_box 'sh -c ". \$HOME/.voice-test/env; pactl info"' < /dev/null > /dev/null 2>&1; then ok=1; break; fi
        sleep 1
    done
    [ -n "$ok" ] || die "the tunnel is up, but the box can't reach the Mac's sound server."
    if on_box 'sh -c ". \$HOME/.voice-test/env; w=\$HOME/.voice-test/wrong; head -c 256 /dev/urandom > \$w; PULSE_COOKIE=\$w pactl info; r=\$?; rm -f \$w; exit \$r"' < /dev/null > /dev/null 2>&1; then
        die "the box got in with a wrong key."
    fi
    kill -0 "$tunnel" 2> /dev/null || die "the connection to the box ended."
    say ""
    say "OPEN: programs on the box can use this Mac's microphone and speakers."
    say "Leave this window as it is. Press ctrl+c to close; it closes by itself after $((LIMIT / 60)) minutes."
    SECONDS=0
    while [ "$SECONDS" -lt "$LIMIT" ]; do
        kill -0 "$tunnel" 2> /dev/null || die "the connection to the box ended."
        kill -0 "$pulse" 2> /dev/null || die "the Mac's sound server ended (log: $D/pulseaudio.log)."
        sleep 1
    done
    say "Time is up."
}

# Ubuntu 24.04's ALSA-to-PulseAudio plugin takes "no timing yet" for a fatal error: it compares with
# PA_ERR_NODATA where PulseAudio returns -PA_ERR_NODATA (alsa-plugins issue 65), which ends Codex's
# voice. This changes that comparison, one byte, in a copy; the system's own file stays as it is.
codex_fix() {
    box_args
    on_box 'sh -s' <<'BOX_END'
set -eu
umask 077
d=${HOME:?}/.voice-test
from=/usr/lib/aarch64-linux-gnu/alsa-lib/libasound_module_pcm_pulse.so
to=$d/libasound_module_pcm_pulse.so
sum() { sha256sum "$1" | cut -d' ' -f1; }
[ -f "$d/made-by-voice-test" ] || { echo "Stopped: run setup.sh box first." >&2; exit 1; }
cmp -s "$HOME/.asoundrc" "$d/asoundrc" || { echo "Stopped: ~/.asoundrc isn't as setup.sh wrote it." >&2; exit 1; }
if [ "$(sum "$from")" != 423f599c49a9d9a0d960e403c6af1387585f6f2dd46cb96469527757bce511c9 ]; then
    echo "Stopped: the box's plugin isn't the version this fix is for. Nothing was changed." >&2; exit 1
fi
cp "$from" "$to"
printf '\061' | dd of="$to" bs=1 seek=11291 conv=notrunc 2>/dev/null
if [ "$(sum "$to")" != 4fccc8984bdec050d21e33224482ba277f221749604b88e1b9befa62b8f22792 ]; then
    rm -f "$to"; echo "Stopped: the corrected copy came out wrong. Nothing was changed." >&2; exit 1
fi
cat > "$d/asoundrc" <<END
# Written by taskman's contrib/remote-voice/setup.sh; its undo.sh removes this file.
pcm_type.pulse { lib "$to" }
pcm.!default { type pulse }
ctl.!default { type pulse }
END
cp "$d/asoundrc" "$HOME/.asoundrc"
echo "Done: programs on the box now use the corrected copy. undo.sh removes it."
BOX_END
}

cmd=${1:-}
if [ $# -gt 0 ]; then shift; fi
case $cmd in
    check) check "$@" ;;
    mac) mac "$@" ;;
    box) box "$@" ;;
    open) open_it ;;
    codex-fix) codex_fix ;;
    try) box_args; on_box_tty 'sh ~/.voice-test/try.sh' ;;
    shell) box_args; on_box_tty 'sh ~/.voice-test/shell.sh' ;;
    *) sed -n '2,13s/^# \{0,1\}//p' "$0"; exit 2 ;;
esac
