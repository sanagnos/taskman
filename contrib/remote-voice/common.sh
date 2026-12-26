# What setup.sh and undo.sh share: messages, and finding and stopping what `setup.sh open` starts.

D="${HOME:?}/.voice-test"
# Where PulseAudio is: the user's Homebrew, if `setup.sh mac` used that, or a copy of its own.
BREW="$D/homebrew"
if [ -s "$D/brew-prefix" ]; then BREW=$(cat "$D/brew-prefix"); fi
PORT=4713

say() { printf '%s\n' "$*"; }
die() { printf 'Stopped: %s\n' "$*" >&2; exit 1; }

# These scripts' sound server, recorder and tunnel, a line each: process id and name. Found by how
# their command lines start, never by a saved id: ids get reused, and a script that was killed
# may not have saved one.
leftovers() {
    ps -xww -o pid=,command= | V_PULSE="$BREW/bin/pulseaudio -n -F $D/mac.pa" \
        V_REC="$BREW/bin/parecord --raw --format=s16le --rate=16000 --channels=1" V_SOCK="/.voice-test/pulse.sock:127.0.0.1:$PORT " awk '
        { pid = $1; sub(/^ *[0-9]+ +/, "") }
        index($0, ENVIRON["V_PULSE"]) == 1 { print pid, "PulseAudio" }
        index($0, ENVIRON["V_REC"]) == 1 { print pid, "recorder" }
        index($0, "ssh -N -T ") == 1 && index($0, ENVIRON["V_SOCK"]) { print pid, "tunnel" }'
}

signal_leftovers() {
    local pid name
    leftovers | while read -r pid name; do kill "$1" "$pid" 2> /dev/null || true; done
}

# Stops them, by force after 5 seconds. Fails if any is still there.
stop_leftovers() {
    local i
    for i in 1 2 3 4 5 6 7 8; do
        [ -n "$(leftovers)" ] || return 0
        if [ "$i" -lt 6 ]; then signal_leftovers -TERM; else signal_leftovers -KILL; fi
        sleep 1
    done
    [ -z "$(leftovers)" ]
}

# Whether a `setup.sh open` runs: its saved id, and that the id is still that script's.
is_open() {
    local pid
    pid=$(cat "$D/open.pid" 2> /dev/null) || return 1
    [ -n "$pid" ] || return 1
    case $(ps -ww -p "$pid" -o command= 2> /dev/null) in *"setup.sh open") return 0 ;; esac
    return 1
}

# For a start or an undo after an `open` that was killed.
clear_leftovers() {
    local found
    found=$(leftovers)
    [ -n "$found" ] || return 0
    say "An earlier \`setup.sh open\` was cut off and left these running, so the microphone may have stayed open:"
    say "$found"
    stop_leftovers || die "couldn't stop them all. Still running: $(leftovers | tr '\n' ' ')"
    say "They're stopped now."
}
