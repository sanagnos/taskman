# Installs PulseAudio, the sound server, on the Mac. Sourced by voice.sh.

set_up_mac() { # SEPARATE, or nothing
    if [ -x "$BREW/bin/pulseaudio" ]; then
        [ -z "$1" ] || [ "$BREW" = "$D/homebrew" ] || say "PulseAudio is already set up, in $BREW. For a separate copy: voice.sh undo first."
        return 0
    fi
    say "Setting up this Mac."
    xcode-select -p > /dev/null 2>&1 || die "Apple's command line tools are missing (xcode-select --install)."
    # Homebrew has ready-made packages for its standard folder only. In any other it would compile
    # them among the user's own, so a separate copy is as quick there and easier to undo.
    local std=/usr/local
    [ "$(uname -m)" != arm64 ] || std=/opt/homebrew
    if [ -x "$std/bin/brew" ] && [ -z "$1" ] && [ ! -e "$D/homebrew" ]; then
        mac_standard "$std"
    else
        mac_separate
    fi
    [ -x "$BREW/bin/pulseaudio" ] || die "the install ended without a pulseaudio program."
}

mac_standard() { # HOMEBREW'S FOLDER
    if [ -x "$1/bin/pulseaudio" ]; then
        say "Homebrew already has PulseAudio, so that's used."
        make_folder
        printf '%s\n' "$1" > "$D/brew-prefix"
        BREW=$1
        return
    fi
    say "This installs PulseAudio with your Homebrew, in $1. Homebrew says:"
    OWN=$1
    own_brew install --dry-run --formula pulseaudio
    say "Undo removes what this adds, but can't take back an upgrade of a package you already have."
    say "For a separate copy that leaves your Homebrew alone, but takes longer: voice.sh --separate BOX"
    ask "Go ahead?" || die "PulseAudio wasn't installed."
    make_folder
    # Kept from the first try, in case one is cut off.
    [ -f "$D/brew-before" ] || own_brew list --formula -1 | LC_ALL=C sort > "$D/brew-before.new"
    [ -f "$D/brew-before" ] || mv "$D/brew-before.new" "$D/brew-before"
    [ -e "$1/etc/pulse" ] || : > "$D/no-brew-etc-pulse"
    printf '%s\n' "$1" > "$D/own-brew"
    HOMEBREW_NO_ASK=1 HOMEBREW_NO_INSTALL_CLEANUP=1 own_brew install --formula pulseaudio ||
        { brew_added; die "Homebrew couldn't install PulseAudio. Run this again, or voice.sh undo to remove what it added."; }
    brew_added
    printf '%s\n' "$1" > "$D/brew-prefix"
    BREW=$1
}

brew_added() { own_brew list --formula -1 | LC_ALL=C sort | LC_ALL=C comm -13 "$D/brew-before" - > "$D/brew-added"; }

mac_separate() {
    say "This downloads a separate copy of Homebrew into $D and builds PulseAudio there."
    say "Your own Homebrew isn't touched. PulseAudio and all it needs are compiled here, which may take a long time."
    say "Leave this window and the Mac's lid open until it's done."
    ask "Go ahead?" || die "PulseAudio wasn't installed."
    make_folder
    # Not the user's, which a standard install that failed may have been using.
    BREW="$D/homebrew"
    rm -f "$D/brew-prefix"
    mkdir -p "$D/brew-cache" "$D/brew-logs" "$D/brew-temp"
    if [ ! -x "$BREW/bin/brew" ]; then
        # Aside first: a download that was cut off would be in the way of the next.
        rm -rf "${D:?}/homebrew" "${D:?}/homebrew.new"
        git clone --depth 1 https://github.com/Homebrew/brew "$D/homebrew.new"
        mv "$D/homebrew.new" "$BREW"
    fi
    # caffeinate: a Mac that goes to sleep by itself stops the build.
    env -u HOMEBREW_PREFIX -u HOMEBREW_CELLAR -u HOMEBREW_REPOSITORY \
        PATH="$BREW/bin:/usr/bin:/bin:/usr/sbin:/sbin" \
        HOMEBREW_CACHE="$D/brew-cache" HOMEBREW_LOGS="$D/brew-logs" HOMEBREW_TEMP="$D/brew-temp" \
        HOMEBREW_NO_ANALYTICS=1 HOMEBREW_NO_ENV_HINTS=1 \
        caffeinate -i "$BREW/bin/brew" install pulseaudio
}
