# Opens the microphone to a box, and closes it again. Sourced by voice.sh.

pulse=
tunnel=
helper=
watcher=
box_open=
close() {
    # Ignored, not reset: a second ctrl+c would end this before the microphone is closed.
    trap '' INT TERM HUP PIPE
    trap - EXIT
    # The window may be gone, and a message that can't be written mustn't end this.
    set +e
    # A signal can arrive during a command whose output is thrown away; bash 3.2 then runs this so too.
    exec 1>&3 2>&4
    local gone=1 p
    [ -z "$watcher" ] || kill -KILL "$watcher" 2> /dev/null || true
    # By id as well as by name, in case ps shows the names differently.
    for p in $tunnel $pulse $helper; do end_child "$p" || gone=; done
    stop_leftovers || gone=
    rm -f "${D:?}/cookie" "${D:?}/wrong-cookie" "${D:?}/level.raw" "${D:?}/answer"
    if [ -n "$gone" ]; then
        say "Closed: the box can no longer use the microphone or speakers."
    else
        say "NOT CLOSED: the microphone may still be open. Still running (process id, name):"
        for p in $tunnel $pulse $helper; do ! is_child "$p" || say "$p"; done
        leftovers
        say "End each with: kill -9 ID"
    fi
    # Only now the box, which may not answer.
    if [ -n "$box_open" ]; then
        limited 10 ssh "${SSH_OPTS[@]}" "${BOX[@]}" \
            'sh -c "rm -f \$HOME/.voice-test/pulse.sock \$HOME/.voice-test/cookie"' < /dev/null > /dev/null 2>&1 ||
            say "Couldn't clear the used key from the box. The next opening makes a new one; undo deletes it."
    fi
    rm -f "${D:?}/open-box"
    release
    [ -n "$gone" ] || exit 1
}

# Whether an id is still a process this script started: ids get reused.
is_child() { [ "$(ps -o ppid= -p "$1" 2> /dev/null | tr -d ' ')" = $$ ]; }

end_child() {
    local i
    for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14; do
        is_child "$1" || return 0
        if [ "$i" -lt 11 ]; then kill "$1" 2> /dev/null || true; else kill -KILL "$1" 2> /dev/null || true; fi
        sleep 0.5
    done
    ! is_child "$1"
}

# Runs a program for at most so many seconds. In the background, as bash acts on a signal only
# between commands: one that hangs would hold up ctrl+c too.
limited() { # SECONDS PROGRAM ARGS...
    local end=$((SECONDS + $1)) r=0
    shift
    "$@" <&0 3>&- 4>&- 9>&- &
    helper=$!
    while kill -0 "$helper" 2> /dev/null; do
        if [ "$SECONDS" -ge "$end" ]; then
            kill "$helper" 2> /dev/null || true
            sleep 0.3
            kill -KILL "$helper" 2> /dev/null || true
            break
        fi
        sleep 0.1
    done
    wait "$helper" 2> /dev/null || r=$?
    helper=
    return "$r"
}

# A PulseAudio command on this Mac, which reaches it by the private socket.
mac_pulse() { # SECONDS KEY-FILE COMMAND...
    local limit=$1 key=$2 tool=$3
    shift 3
    limited "$limit" env PULSE_SERVER="unix:$SOCK" PULSE_COOKIE="$key" XDG_CONFIG_HOME="$D/config" \
        PULSE_RUNTIME_PATH="$D/run" PULSE_STATE_PATH="$D/state" "$BREW/bin/$tool" "$@" < /dev/null
}

hears_something() { # a denied microphone records pure zeros
    local n
    mac_pulse 4 "$D/cookie" parecord --raw --format=s16le --rate=16000 --channels=1 \
        > "$D/level.raw" 2> /dev/null || true
    n=$(LC_ALL=C tr -d '\000' < "$D/level.raw" | wc -c)
    rm -f "${D:?}/level.raw"
    [ "$n" -gt 0 ]
}

# The box's home folder, as it says: it goes into ssh's -R, where ssh would put this Mac's
# environment variables in for ${NAME}, so nothing but a plain path will do.
box_home() { # ANSWER-FILE
    (
        LC_ALL=C
        home=$(sed -n 's/^voice-test-home=//p' "$1")
        case $home in /*) ;; *) exit 1 ;; esac
        case $home in *[!A-Za-z0-9/._+@-]*) exit 1 ;; esac
        printf '%s' "$home"
    )
}

check_home() {
    # In PulseAudio's settings, ssh's -R and a socket's name, these would mean something else.
    case $SOCK in *[[:space:]:%\$\"\'\\]*) die "your home folder's name has a space or a sign these scripts can't handle: $HOME" ;; esac
    [ "$(printf '%s' "$SOCK" | wc -c)" -lt 104 ] || die "your home folder's path is too long for a socket: $HOME"
}

open_it() {
    clear_leftovers
    exec 3>&1 4>&2
    trap close EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM HUP
    printf '%s\n' "${BOX[@]}" > "$D/open-box"
    mkdir -p "$D/run" "$D/state" "$D/config"
    chmod 700 "$D/run"
    # The limit counts from here, so that nothing before "OPEN" is outside it.
    local deadline=$((SECONDS + LIMIT))
    # If this script is killed outright, it can't close: this does. It also keeps the time limit, in
    # case this script hangs.
    (
        trap '' INT HUP
        while is_open && [ "$SECONDS" -lt $((deadline + 60)) ]; do sleep 2; done
        stop_leftovers
    ) > /dev/null 2>&1 < /dev/null 3>&- 4>&- &
    # disown: or bash prints a job's whole command when it's killed.
    watcher=$!
    disown
    # A new key each time, so one that leaked is worth nothing later.
    head -c 256 /dev/urandom > "$D/cookie"
    head -c 256 /dev/urandom > "$D/wrong-cookie"
    # A socket in a folder only this user can enter, not a port: another account on this Mac could
    # take a port first, and be sent the key.
    rm -f "$SOCK"
    cat > "$D/mac.pa" <<END
load-module module-coreaudio-detect
load-module module-native-protocol-unix socket=$SOCK auth-cookie=$D/cookie
END
    # A child of this terminal, not a service: macOS then asks about the terminal's microphone.
    # No module loading once started: a program on the box could otherwise open the microphone wider.
    XDG_CONFIG_HOME="$D/config" PULSE_RUNTIME_PATH="$D/run" PULSE_STATE_PATH="$D/state" \
        "$BREW/bin/pulseaudio" -n -F "$D/mac.pa" --daemonize=no --use-pid-file=no \
        --exit-idle-time=-1 --disable-shm=yes --disallow-module-loading=yes --disallow-exit=yes \
        --log-level=debug --log-target=stderr > "$D/pulseaudio.log" 2>&1 3>&- 4>&- &
    pulse=$!
    local ok= r=0 end home
    say "Starting the Mac's sound server (up to 30 seconds). Allow the microphone if macOS asks."
    # It answers only once it has opened every sound device, which a question from macOS can hold up.
    end=$((SECONDS + 30))
    while [ "$SECONDS" -lt "$end" ]; do
        kill -0 "$pulse" 2> /dev/null || break
        if mac_pulse 10 "$D/cookie" pactl info > /dev/null 2> "$D/pactl.log"; then ok=1; break; fi
        sleep 1
    done
    if [ -z "$ok" ]; then
        tail -15 "$D/pulseaudio.log" >&2
        if kill -0 "$pulse" 2> /dev/null; then
            die "PulseAudio runs but didn't answer in 30 seconds. pactl said: $(tail -1 "$D/pactl.log"). Whole log: $D/pulseaudio.log"
        fi
        wait "$pulse" || r=$?
        die "PulseAudio ended by itself, with status $r. Whole log: $D/pulseaudio.log"
    fi
    disown "$pulse"
    if mac_pulse 10 "$D/wrong-cookie" pactl info > /dev/null 2>&1; then
        die "PulseAudio let in a wrong key. Nothing was opened to the box."
    fi
    say "The Mac's sound server runs, and refuses a wrong key."
    mac_pulse 10 "$D/cookie" pactl get-default-source > "$D/answer" 2> /dev/null || true
    say "Microphone: $(cat "$D/answer")"
    mac_pulse 10 "$D/cookie" pactl get-default-sink > "$D/answer" 2> /dev/null || true
    say "Speakers:   $(cat "$D/answer")"

    say "Say something for 4 seconds. If macOS asks about the microphone, allow it."
    hears_something || { say "Only silence. Once more: speak for 4 seconds."; hears_something; } ||
        die "macOS gives only silence. See System Settings, Privacy & Security, Microphone: your terminal must be on."
    say "The Mac hears you."

    say "Connecting the box."
    box_open=1
    limited 30 ssh "${SSH_OPTS[@]}" "${BOX[@]}" \
        'sh -c "umask 077; cd \$HOME/.voice-test && rm -f pulse.sock && cat > cookie && echo voice-test-home=\$HOME"' \
        < "$D/cookie" > "$D/answer" || die "couldn't reach the box."
    home=$(box_home "$D/answer") || die "the box's home folder isn't a plain path, so nothing was opened."
    # The box's cat ends when nothing can write to this pipe any more, which only this script does: if
    # it's killed, watcher and all, the tunnel ends too, but only once no program on the box is
    # connected through it, as ssh waits for those.
    rm -f "$D/run/hold"
    mkfifo "$D/run/hold"
    ssh -T "${SSH_OPTS[@]}" -o ServerAliveInterval=15 -o ServerAliveCountMax=3 \
        -R "$home/.voice-test/pulse.sock:$SOCK" "${BOX[@]}" 'cat > /dev/null' \
        < "$D/run/hold" > /dev/null 3>&- 4>&- &
    tunnel=$!
    disown
    # Read and write: opening it to write only would wait for a reader.
    exec 9<> "$D/run/hold"
    ok=
    end=$((SECONDS + 60))
    while [ "$SECONDS" -lt "$end" ]; do
        is_child "$tunnel" || die "the connection to the box ended (ssh's message is above)."
        if limited 20 ssh "${SSH_OPTS[@]}" "${BOX[@]}" 'pactl info' < /dev/null > /dev/null 2>&1; then ok=1; break; fi
        sleep 1
    done
    [ -n "$ok" ] || die "the box can't reach the Mac's sound server. If ssh said above that forwarding failed, the box doesn't allow it."
    # Passes only with the refusal itself: no answer isn't one.
    limited 30 ssh "${SSH_OPTS[@]}" "${BOX[@]}" \
        'sh -c "w=\$HOME/.voice-test/wrong; head -c 256 /dev/urandom > \$w; if PULSE_COOKIE=\$w pactl info > /dev/null 2>&1; then echo voice-let-in; else echo voice-refused; fi; rm -f \$w"' \
        < /dev/null > "$D/answer" 2> /dev/null || die "the box stopped answering."
    grep -q '^voice-refused' "$D/answer" || die "the box got in with a wrong key."
    is_child "$tunnel" || die "the connection to the box ended."
    say ""
    say "OPEN: any program running as you on the box can use this Mac's microphone and speakers."
    say "Log in to the box as usual, in another window, and use /voice."
    say "Leave this window as it is. Press ctrl+c to close; it closes by itself after $((LIMIT / 3600))h."
    while [ "$SECONDS" -lt "$deadline" ]; do
        is_child "$tunnel" || die "the connection to the box ended."
        is_child "$pulse" || die "the Mac's sound server ended (log: $D/pulseaudio.log)."
        sleep 1 9>&-
    done
    say "Time is up."
}
