# Sets up a box: the sound packages, and settings that send its sound to the Mac.

# Keeps in packages-added only what's installed now.
trim() {
    [ -f "$d/packages-added" ] || return 0
    installed | LC_ALL=C comm -12 "$d/packages-added" - > "$d/packages-added.new"
    mv "$d/packages-added.new" "$d/packages-added"
}

command -v apt-get > /dev/null || { echo "Stopped: this box has no apt-get." >&2; exit 1; }
if [ -e "$HOME/.asoundrc" ] && ! same "$HOME/.asoundrc" "$d/asoundrc"; then
    echo "Stopped: ~/.asoundrc exists already. Nothing was installed." >&2; exit 1
fi
p=$HOME/.config/pulse
if [ -e "$p/client.conf" ] && ! same "$p/client.conf" "$d/client.conf"; then
    echo "Stopped: ~/.config/pulse/client.conf exists already. Nothing was installed." >&2; exit 1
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
    [ "$r" = 0 ] || { echo "Stopped: the install failed (above). voice.sh undo removes what it did install." >&2; exit 1; }
fi

# Undo removes these folders if they weren't there before.
if [ ! -e "$HOME/.config" ]; then : > "$d/no-config-folder"; fi
if [ ! -e "$p" ]; then : > "$d/no-pulse-folder"; fi
if [ ! -f "$d/asoundrc" ] && grep -qs '"voice"' "$HOME/.claude/settings.json"; then : > "$d/had-voice-setting"; fi

# Settings files rather than variables, so that any login finds the Mac's sound.
cat > "$d/client.conf" <<END
# Written by taskman's contrib/remote-voice; its undo removes this file.
default-server = unix:$d/pulse.sock
cookie-file = $d/cookie
autospawn = no
enable-shm = no
enable-memfd = no
END
mkdir -p "$p"
cp "$d/client.conf" "$p/client.conf"
fix_plugin
{
    echo "# Written by taskman's contrib/remote-voice; its undo removes this file."
    [ -z "$plugin" ] || echo "pcm_type.pulse { lib \"$plugin\" }"
    echo "pcm.!default { type pulse }"
    echo "ctl.!default { type pulse }"
} > "$d/asoundrc"
cp "$d/asoundrc" "$HOME/.asoundrc"
# From the first version, which needed a shell of its own.
rm -f "$d/env" "$d/shell.sh" "$d/try.sh" "$d/setup-box.sh"
echo "$1" > "$d/ready"
echo "The box is ready."
