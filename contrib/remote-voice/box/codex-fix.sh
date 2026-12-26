# Ubuntu 24.04's ALSA-to-PulseAudio plugin takes "no timing yet" for a fatal error: it compares with
# PA_ERR_NODATA where PulseAudio returns -PA_ERR_NODATA (alsa-plugins issue 65), which ends Codex's
# voice. This changes that comparison, one byte, in a copy; the system's own file stays as it is.

from=/usr/lib/aarch64-linux-gnu/alsa-lib/libasound_module_pcm_pulse.so
to=$d/libasound_module_pcm_pulse.so
sum() { sha256sum "$1" | cut -d' ' -f1; }
same "$HOME/.asoundrc" "$d/asoundrc" || { echo "Stopped: ~/.asoundrc isn't as voice.sh wrote it." >&2; exit 1; }
if [ "$(sum "$from")" != 423f599c49a9d9a0d960e403c6af1387585f6f2dd46cb96469527757bce511c9 ]; then
    echo "Stopped: the box's plugin isn't the version this fix is for. Nothing was changed." >&2; exit 1
fi
cp "$from" "$to"
printf '\061' | dd of="$to" bs=1 seek=11291 conv=notrunc 2>/dev/null
if [ "$(sum "$to")" != 4fccc8984bdec050d21e33224482ba277f221749604b88e1b9befa62b8f22792 ]; then
    rm -f "$to"; echo "Stopped: the corrected copy came out wrong. Nothing was changed." >&2; exit 1
fi
cat > "$d/asoundrc" <<END
# Written by taskman's contrib/remote-voice; its undo removes this file.
pcm_type.pulse { lib "$to" }
pcm.!default { type pulse }
ctl.!default { type pulse }
END
cp "$d/asoundrc" "$HOME/.asoundrc"
echo "Done: programs on the box now use the corrected copy. voice.sh undo removes it."
