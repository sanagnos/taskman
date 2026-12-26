# Takes the setup away again, from the boxes and then the Mac. Sourced by voice.sh.

undo() {
    local f
    [ -e "$D" ] || { say "Nothing to undo: there's no $D on this Mac."; return; }
    claim || die "voice.sh is running in another window. Press ctrl+c there, then run this again."
    trap release EXIT
    clear_leftovers
    if [ "${#BOX[@]}" -gt 0 ]; then
        if [ -z "$forget" ]; then undo_box; else
            [ -f "$(box_file)" ] || die "no such box is set up: $(quoted "${BOX[@]}"). It must be written as it was then."
            rm -f "$(box_file)"
            say "Forgotten: $(quoted "${BOX[@]}")"
        fi
        say "This Mac's part stays. \`voice.sh undo\` removes that too."
        return
    fi
    [ -z "$forget" ] || die "say which box to forget."
    for f in "$D"/boxes/*; do
        [ -f "$f" ] || continue
        read_box "$f"
        undo_box
    done
    if [ -z "$keep" ] && [ -f "$D/brew-before" ] && [ -n "$OWN" ]; then remove_brew_packages; fi
    rm -rf "${HOME:?}/.voice-test"
    say "This Mac: ~/.voice-test is gone."
    say "If you allowed your terminal the microphone only for this, turn it off in System Settings, Privacy & Security, Microphone."
}

undo_box() {
    say "Removing it from the box: $(quoted "${BOX[@]}")"
    run_on_box undo $keep ||
        die "that box wasn't fully undone, so this Mac was left as it is. Run this again, or if the box is gone: voice.sh undo --forget $(quoted "${BOX[@]}")"
    rm -f "$(box_file)"
}

# What install.sh added to the user's own Homebrew, less what they or another package now use.
remove_brew_packages() {
    local f others changed=1
    [ -x "$OWN/bin/brew" ] || { say "Homebrew is gone from $OWN, so there are no packages to remove."; return; }
    export HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_AUTOREMOVE=1 HOMEBREW_NO_INSTALL_CLEANUP=1 HOMEBREW_NO_ENV_HINTS=1
    own_brew list --formula -1 > "$D/brew-now" || die "Homebrew couldn't list its packages. Nothing was removed on this Mac."
    LC_ALL=C sort "$D/brew-now" > "$D/brew-sorted"
    # An install that was cut off left no list of what it added.
    [ -f "$D/brew-added" ] || LC_ALL=C comm -13 "$D/brew-before" "$D/brew-sorted" > "$D/brew-added"
    LC_ALL=C comm -12 "$D/brew-added" "$D/brew-sorted" > "$D/brew-remove"
    own_brew list --formula --installed-on-request > "$D/brew-asked" || die "Homebrew couldn't say which packages you asked for. Nothing was removed on this Mac."
    # One that stays may need others, so look again until nothing changes.
    while [ -n "$changed" ]; do
        changed=
        for f in $(cat "$D/brew-remove"); do
            others=$(own_brew uses --installed "$f") || die "Homebrew couldn't say what needs $f. Nothing was removed on this Mac."
            others=$(printf '%s\n' "$others" | grep -vxF -f "$D/brew-remove" | grep . || true)
            if [ -n "$others" ]; then say "Leaving $f: needed by" $others
            elif [ "$f" != pulseaudio ] && grep -qxF "$f" "$D/brew-asked"; then say "Leaving $f: you've installed it yourself since."
            else continue; fi
            grep -vxF "$f" "$D/brew-remove" > "$D/brew-kept" || true
            mv "$D/brew-kept" "$D/brew-remove"
            changed=1
        done
    done
    if [ -s "$D/brew-remove" ]; then
        say "Removing these from your Homebrew, which voice.sh installed:"
        sed 's/^/  /' "$D/brew-remove"
        ask "Go ahead?" || die "nothing was removed on this Mac. To undo the rest and leave the packages: voice.sh undo --keep-packages"
        own_brew uninstall --formula $(cat "$D/brew-remove") || die "Homebrew couldn't remove them all. Run this again."
    fi
    # Homebrew leaves a package's settings behind.
    if [ -f "$D/no-brew-etc-pulse" ] && [ ! -x "$OWN/bin/pulseaudio" ]; then
        rm -rf "${OWN:?}/etc/pulse"
    fi
}
