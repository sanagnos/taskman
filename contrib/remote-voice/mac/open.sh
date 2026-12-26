# Opens the microphone to a box, and closes it again. Sourced by voice.sh.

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
            say "Couldn't clear the used key from the box. The next opening makes a new one; undo deletes it."
    fi
    rm -f "${D:?}/open.pid" "${D:?}/open-box"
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
    clear_leftovers
    if /usr/sbin/lsof -nP -iTCP:$PORT -sTCP:LISTEN > /dev/null 2>&1; then
        die "another program on this Mac uses port $PORT."
    fi
    trap close EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM HUP
    echo $$ > "$D/open.pid"
    printf '%s\n' "${BOX[@]}" > "$D/open-box"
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
        sed -n 's/^voice-test-home=//p') || die "couldn't reach the box."
    [ -n "$home" ] || die "the box didn't answer as expected."
    ssh -N -T "${SSH_OPTS[@]}" -o ExitOnForwardFailure=yes -o ServerAliveInterval=15 -o ServerAliveCountMax=3 \
        -R "$home/.voice-test/pulse.sock:127.0.0.1:$PORT" "${BOX[@]}" < /dev/null &
    tunnel=$!
    disown
    ok=
    for i in 1 2 3 4 5 6 7 8 9 10; do
        kill -0 "$tunnel" 2> /dev/null || die "the box refused the tunnel (ssh's message is above)."
        if on_box 'pactl info' < /dev/null > /dev/null 2>&1; then ok=1; break; fi
        sleep 1
    done
    [ -n "$ok" ] || die "the tunnel is up, but the box can't reach the Mac's sound server."
    if on_box 'sh -c "w=\$HOME/.voice-test/wrong; head -c 256 /dev/urandom > \$w; PULSE_COOKIE=\$w pactl info; r=\$?; rm -f \$w; exit \$r"' < /dev/null > /dev/null 2>&1; then
        die "the box got in with a wrong key."
    fi
    kill -0 "$tunnel" 2> /dev/null || die "the connection to the box ended."
    say ""
    say "OPEN: any program running as you on the box can use this Mac's microphone and speakers."
    say "Log in to the box as usual, in another window, and use /voice."
    say "Leave this window as it is. Press ctrl+c to close; it closes by itself after $((LIMIT / 3600))h."
    SECONDS=0
    while [ "$SECONDS" -lt "$LIMIT" ]; do
        kill -0 "$tunnel" 2> /dev/null || die "the connection to the box ended."
        kill -0 "$pulse" 2> /dev/null || die "the Mac's sound server ended (log: $D/pulseaudio.log)."
        sleep 1
    done
    say "Time is up."
}
