# Takes the setup away from a box. All in a function: it deletes the file it runs from.

main() {
    if [ ! -e "$d/packages-added" ] && [ ! -e "$d/client.conf" ] && [ ! -e "$d/client.conf.new" ]; then
        rm -rf "${HOME:?}/.voice-test"
        echo "Nothing to undo on this box."; exit 0
    fi
    if [ "${1:-}" != keep-packages ] && [ -s "$d/packages-added" ]; then
        installed | LC_ALL=C comm -12 "$d/packages-added" - > "$d/remove"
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
    rm -rf "${HOME:?}/.voice-test"
    if [ "${1:-}" = keep-packages ]; then echo "The box: settings and ~/.voice-test are gone; the packages stay."
    else echo "The box: packages, settings and ~/.voice-test are gone."; fi
}
main "$@"
