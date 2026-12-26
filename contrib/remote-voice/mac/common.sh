# What the Mac's side shares: messages, the boxes and reaching them, and finding and stopping what an
# opening starts. Sourced by voice.sh.

D="${HOME:?}/.voice-test"
# Where PulseAudio is: the user's Homebrew, if install.sh used that, or a copy of its own.
BREW="$D/homebrew"
if [ -s "$D/brew-prefix" ]; then BREW=$(cat "$D/brew-prefix"); fi
# Rehearsals must set another: a tunnel on this port is taken for one of ours, and stopped.
PORT=${VOICE_TEST_PORT:-4713}
MARK=made-by-voice-test
# What box/setup.sh leaves on a box that's ready; raise it when boxes must be set up again.
READY=3
SSH_OPTS=(-o ControlMaster=no -o ControlPath=none -o ForwardAgent=no -o ForwardX11=no -o ConnectTimeout=15)

say() { printf '%s\n' "$*"; }
die() { printf 'Stopped: %s\n' "$*" >&2; exit 1; }

# The user's own Homebrew, with their umask: under 077, what it writes could be unreadable to the
# Mac's other accounts.
own_brew() { (umask "$USER_UMASK" && "$BREW/bin/brew" "$@"); }

ask() {
    local a
    printf '%s [y/N] ' "$1"
    read -r a || a=
    case $a in y | Y | yes) ;; *) return 1 ;; esac
}

own_folder() {
    if [ -e "$D" ] && [ ! -f "$D/$MARK" ]; then
        die "$D exists and isn't from these scripts. Move it away first."
    fi
    # The first version kept its only box here.
    if [ -f "$D/ssh-args" ]; then
        (read_box "$D/ssh-args" && remember_box) && rm -f "$D/ssh-args"
    fi
}

make_folder() {
    mkdir -p "$D/boxes"
    chmod 700 "$D"
    : > "$D/$MARK"
}

# A box is the words after `ssh`, kept a line each, in a file named after their checksum.
box_file() { printf '%s/boxes/%s' "$D" "$(printf '%s\n' "${BOX[@]}" | cksum | tr ' ' -)"; }
remember_box() { make_folder; printf '%s\n' "${BOX[@]}" > "$(box_file)"; }
read_box() { # FILE
    BOX=()
    local line
    while IFS= read -r line; do BOX+=("$line"); done < "$1"
}

on_box() { ssh "${SSH_OPTS[@]}" "${BOX[@]}" "$@"; }

# Runs a script of box/ on the box, in a terminal so that it can ask.
run_on_box() { # NAME ARGS...
    local name=$1
    shift
    cat "$HERE/box/common.sh" "$HERE/box/plugin.sh" "$HERE/box/$name.sh" |
        on_box 'sh -c "umask 077; d=\$HOME/.voice-test; if [ -e \$d ] && [ ! -f \$d/made-by-voice-test ]; then echo \"~/.voice-test on the box is not from these scripts\" >&2; exit 1; fi; mkdir -p \$d && : > \$d/made-by-voice-test && cat > \$d/run.sh"' || return
    ssh -t "${SSH_OPTS[@]}" "${BOX[@]}" "sh ~/.voice-test/run.sh $*"
}

set_up_box() {
    local state
    state=$(on_box "sh -c 'cd && [ -f .asoundrc ] && [ -f .config/pulse/client.conf ] && [ \"\$(cat .voice-test/ready)\" = $READY ] && echo voice-ready || echo voice-new' 2> /dev/null" < /dev/null) ||
        die "couldn't reach the box with: ssh ${BOX[*]}"
    # Before the setup, so that undo knows of a box whose setup was cut off.
    remember_box
    case $state in *voice-ready*) return ;; esac
    say "Setting up the box."
    run_on_box setup "$READY" || die "the box isn't set up."
}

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

# Whether an opening runs: its saved id, and that the id is still voice.sh's.
is_open() {
    local pid
    pid=$(cat "$D/open.pid" 2> /dev/null) || return 1
    [ -n "$pid" ] || return 1
    case $(ps -ww -p "$pid" -o command= 2> /dev/null) in *bash*"voice.sh "*) return 0 ;; esac
    return 1
}

# For a start or an undo after an `open` that was killed.
clear_leftovers() {
    local found
    found=$(leftovers)
    [ -n "$found" ] || return 0
    say "An earlier opening was cut off and left these running, so the microphone may have stayed open:"
    say "$found"
    stop_leftovers || die "couldn't stop them all. Still running: $(leftovers | tr '\n' ' ')"
    say "They're stopped now."
}
