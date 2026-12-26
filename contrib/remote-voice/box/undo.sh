# Takes the setup away from a box. All in a function: it deletes the file it runs from.

# A ~/.asoundrc the user has changed stays, so the plugin it names must too.
uses_plugin() { grep -qsF "$d/libasound_module_pcm_pulse.so" "$HOME/.asoundrc"; }

# Leaves out what the user has asked apt for since, with what that needs.
keep_wanted() {
    apt-mark showmanual | named | LC_ALL=C comm -12 "$d/remove" - > "$d/manual"
    for w in $want; do echo "$w"; done | named | LC_ALL=C comm -23 "$d/manual" - > "$d/wanted"
    for w in $(cat "$d/wanted"); do
        echo "Leaving $w and what it needs: you've installed it yourself since."
        { echo "$w"; apt-cache depends --recurse --installed --important "$w" | grep '^[a-z0-9]'; } |
            named | LC_ALL=C comm -23 "$d/remove" - > "$d/remove.new"
        mv "$d/remove.new" "$d/remove"
    done
}

main() {
    if [ ! -e "$d/packages-added" ] && [ ! -e "$d/client.conf" ] && [ ! -e "$d/client.conf.new" ]; then
        if uses_plugin; then echo "Nothing more to undo on this box: your ~/.asoundrc uses the plugin in ~/.voice-test."; exit 0; fi
        rm -rf "${HOME:?}/.voice-test"
        echo "Nothing to undo on this box."; exit 0
    fi
    if [ "${1:-}" != keep-packages ] && [ -s "$d/packages-added" ]; then
        installed | LC_ALL=C comm -12 "$d/packages-added" - > "$d/remove"
        keep_wanted
        if [ -s "$d/remove" ]; then
            sim=$(LC_ALL=C apt-get -s purge $(cat "$d/remove"))
            printf '%s\n' "$sim" | sed -En 's/^(Purg|Remv|Inst) ([^ ]*).*/\2/p' | named |
                LC_ALL=C comm -13 "$d/remove" - > "$d/others"
            if [ -s "$d/others" ]; then
                echo "Stopped: removing the packages voice.sh installed would also change these, which it didn't install:" >&2
                sed 's/^/  /' "$d/others" >&2
                echo "Nothing was removed. To undo the rest and leave the packages: voice.sh undo --keep-packages" >&2
                exit 1
            fi
            echo "Removing the packages voice.sh installed. Check apt's list before you say yes:"
            $s apt-get purge $(cat "$d/remove")
            left=$(installed | LC_ALL=C comm -12 "$d/remove" -)
            [ -z "$left" ] || { echo "Stopped: still installed:" $left >&2; exit 1; }
        fi
    fi
    if [ -f "$HOME/.asoundrc" ]; then
        if ours asoundrc "$HOME/.asoundrc"; then rm -f "$HOME/.asoundrc"
        else echo "Left ~/.asoundrc: it isn't as voice.sh wrote it."; fi
    fi
    p=$HOME/.config/pulse
    if [ -f "$p/client.conf" ]; then
        if ours client.conf "$p/client.conf"; then rm -f "$p/client.conf"
        else echo "Left ~/.config/pulse/client.conf: it isn't as voice.sh wrote it."; fi
    fi
    if [ -f "$d/no-pulse-folder" ] && [ -d "$p" ]; then
        for l in "$p"/*-runtime; do
            [ -L "$l" ] || continue
            case $(readlink "$l") in /tmp/pulse-*) rmdir "$(readlink "$l")" 2>/dev/null || true ;; esac
            rm -f "$l"
        done
        rm -f "$p/cookie"
        rmdir "$p" 2>/dev/null || echo "Left ~/.config/pulse: it has files these scripts didn't make."
    fi
    if [ -f "$d/no-config-folder" ]; then rmdir "$HOME/.config" 2>/dev/null || true; fi
    if [ ! -f "$d/had-voice-setting" ] && grep -qs '"voice"' "$HOME/.claude/settings.json"; then
        echo "Claude on the box now has a voice setting it didn't have before: run /voice off there."
    fi
    if uses_plugin; then
        echo "Left the sound plugin in ~/.voice-test, as your ~/.asoundrc uses it."
        find "$d" -mindepth 1 ! -name made-by-voice-test ! -name libasound_module_pcm_pulse.so -delete
    else
        rm -rf "${HOME:?}/.voice-test"
    fi
    if [ "${1:-}" = keep-packages ]; then echo "The box: its settings are gone; the packages stay."
    else echo "The box: its packages and settings are gone."; fi
}
main "$@"
