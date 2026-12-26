#!/bin/bash
# Takes the remote voice setup away again, from the box and then this Mac. Run on the Mac.
#
#   undo.sh                  both
#   undo.sh box              the box only, such as before trying another; PulseAudio stays
#   undo.sh mac              this Mac only, for a box that's gone
#   undo.sh keep-packages    both, but leave the packages, on the box and in your Homebrew
set -euo pipefail

. "$(dirname "$0")/common.sh"

what=${1:-both}
case $what in both | box | mac | keep-packages) ;; *) sed -n '2,7s/^# \{0,1\}//p' "$0"; exit 2 ;; esac
[ -e "$D" ] || { say "Nothing to undo: there's no $D on this Mac."; exit 0; }
[ -f "$D/made-by-voice-test" ] || die "$D isn't from these scripts, so it was left alone."
if is_open; then die "the microphone is still open. Press ctrl+c in its window, then run this again."; fi
clear_leftovers

if [ "$what" != mac ] && [ -f "$D/ssh-args" ]; then
    BOX=()
    while IFS= read -r line; do BOX+=("$line"); done < "$D/ssh-args"
    opts=(-o ControlMaster=no -o ControlPath=none -o ForwardAgent=no -o ForwardX11=no -o ConnectTimeout=15)
    unreached="the box wasn't fully undone, so this Mac was left as it is. Run this again, or \`undo.sh mac\` if the box is gone."
    ssh "${opts[@]}" "${BOX[@]}" 'sh -c "umask 077; mkdir -p \$HOME/.voice-test && cat > \$HOME/.voice-test/undo-box.sh"' <<'BOX_END' || die "$unreached"
main() {
    set -eu
    d=${HOME:?}/.voice-test
    s=; [ "$(id -u)" = 0 ] || s=sudo
    if [ ! -f "$d/made-by-voice-test" ]; then
        rm -f "$d/undo-box.sh"; rmdir "$d" 2>/dev/null || true
        echo "Nothing to undo on the box."; exit 0
    fi
    if [ "${1:-}" != keep-packages ] && [ -s "$d/packages-added" ]; then
        native=$(dpkg --print-architecture)
        named() { sed "s/:all\$//; /:/!s/\$/:$native/" | LC_ALL=C sort -u; }
        installed() { dpkg-query -W -f '${db:Status-Abbrev} ${Package}:${Architecture}\n' | sed -n '/^.[nc]/!s/^.* //p' | named; }
        installed | LC_ALL=C comm -12 "$d/packages-added" - > "$d/remove"
        if [ -s "$d/remove" ]; then
            sim=$(LC_ALL=C apt-get -s purge $(cat "$d/remove"))
            printf '%s\n' "$sim" | sed -En 's/^(Purg|Remv|Inst) ([^ ]*).*/\2/p' | named |
                LC_ALL=C comm -13 "$d/remove" - > "$d/others"
            if [ -s "$d/others" ]; then
                echo "Stopped: removing the packages setup.sh installed would also change these, which it didn't install:" >&2
                sed 's/^/  /' "$d/others" >&2
                echo "Nothing was removed. To undo the rest and leave the packages: undo.sh keep-packages" >&2
                exit 1
            fi
            echo "Removing the packages setup.sh installed. Check apt's list before you say yes:"
            $s apt-get purge $(cat "$d/remove")
            left=$(installed | LC_ALL=C comm -12 "$d/remove" -)
            [ -z "$left" ] || { echo "Stopped: still installed:" $left >&2; exit 1; }
        fi
    fi
    if [ -f "$HOME/.asoundrc" ]; then
        if cmp -s "$HOME/.asoundrc" "$d/asoundrc"; then rm -f "$HOME/.asoundrc"
        else echo "Left ~/.asoundrc: it isn't as setup.sh wrote it."; fi
    fi
    p=$HOME/.config/pulse
    if [ -f "$d/no-pulse-folder" ] && [ -d "$p" ]; then
        for l in "$p"/*-runtime; do
            [ -L "$l" ] || continue
            case $(readlink "$l") in /tmp/pulse-*) rmdir "$(readlink "$l")" 2>/dev/null || true ;; esac
            rm -f "$l"
        done
        rm -f "$p/cookie"
        rmdir "$p" 2>/dev/null || echo "Left ~/.config/pulse: it has files these scripts didn't make."
    fi
    if [ ! -f "$d/had-voice-setting" ] && grep -qs '"voice"' "$HOME/.claude/settings.json"; then
        echo "Claude on the box now has a voice setting it didn't have before: run /voice off there."
    fi
    rm -rf "${HOME:?}/.voice-test"
    if [ "${1:-}" = keep-packages ]; then echo "The box: ~/.asoundrc and ~/.voice-test are undone; the packages stay."
    else echo "The box: packages, ~/.asoundrc and ~/.voice-test are undone."; fi
}
main "$@"
BOX_END
    ssh -t "${opts[@]}" "${BOX[@]}" "sh ~/.voice-test/undo-box.sh $what" || die "$unreached"
    rm -f "${D:?}/ssh-args"
fi

if [ "$what" = box ]; then say "This Mac: PulseAudio stays. undo.sh removes it."; exit 0; fi

# What `setup.sh mac` added to the user's own Homebrew, less what they or another package now use.
remove_brew_packages() {
    local brew="$BREW/bin/brew" f others changed=1 a
    [ -x "$brew" ] || { say "Homebrew is gone from $BREW, so there are no packages to remove."; return; }
    export HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_AUTOREMOVE=1 HOMEBREW_NO_INSTALL_CLEANUP=1 HOMEBREW_NO_ENV_HINTS=1
    "$brew" list --formula -1 > "$D/brew-now" || die "Homebrew couldn't list its packages. Nothing was removed on this Mac."
    LC_ALL=C sort "$D/brew-now" > "$D/brew-sorted"
    # An install that was cut off left no list of what it added.
    [ -f "$D/brew-added" ] || LC_ALL=C comm -13 "$D/brew-before" "$D/brew-sorted" > "$D/brew-added"
    LC_ALL=C comm -12 "$D/brew-added" "$D/brew-sorted" > "$D/brew-remove"
    "$brew" list --formula --installed-on-request > "$D/brew-asked" || die "Homebrew couldn't say which packages you asked for. Nothing was removed on this Mac."
    # One that stays may need others, so look again until nothing changes.
    while [ -n "$changed" ]; do
        changed=
        for f in $(cat "$D/brew-remove"); do
            others=$("$brew" uses --installed "$f") || die "Homebrew couldn't say what needs $f. Nothing was removed on this Mac."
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
        say "Removing these from your Homebrew, which setup.sh installed:"
        sed 's/^/  /' "$D/brew-remove"
        printf 'Go ahead? [y/N] '
        read -r a || a=
        case $a in y | Y | yes) ;; *) die "nothing was removed on this Mac. To undo the rest and leave the packages: undo.sh keep-packages" ;; esac
        "$brew" uninstall --formula $(cat "$D/brew-remove") || die "Homebrew couldn't remove them all. Run this again."
    fi
    # Homebrew leaves a package's settings behind.
    if [ -f "$D/no-brew-etc-pulse" ] && [ ! -x "$BREW/bin/pulseaudio" ]; then
        rm -rf "${BREW:?}/etc/pulse"
    fi
}
if [ "$what" != keep-packages ] && [ -f "$D/brew-before" ]; then remove_brew_packages; fi

rm -rf "${HOME:?}/.voice-test"
say "This Mac: ~/.voice-test is gone."
say "If you allowed your terminal the microphone only for this, turn it off in System Settings, Privacy & Security, Microphone."
