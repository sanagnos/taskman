# Ubuntu 24.04's ALSA-to-PulseAudio plugin takes "no timing yet" for a fatal error: it compares with
# PA_ERR_NODATA where PulseAudio returns -PA_ERR_NODATA (alsa-plugins issue 65), which ends Codex's
# voice. This changes that comparison, one byte, in a copy; the system's own file stays as it is.
# Sets $plugin to the copy, or to nothing where the plugin isn't the one version this is for.
fix_plugin() {
    from=/usr/lib/aarch64-linux-gnu/alsa-lib/libasound_module_pcm_pulse.so
    plugin=$d/libasound_module_pcm_pulse.so
    sum() { sha256sum "$1" 2>/dev/null | cut -d' ' -f1; }
    if [ "$(sum "$from")" = 423f599c49a9d9a0d960e403c6af1387585f6f2dd46cb96469527757bce511c9 ]; then
        # Made aside and renamed: a program may have the last copy loaded.
        cp "$from" "$plugin.new"
        printf '\061' | dd of="$plugin.new" bs=1 seek=11291 conv=notrunc 2>/dev/null
        if [ "$(sum "$plugin.new")" = 4fccc8984bdec050d21e33224482ba277f221749604b88e1b9befa62b8f22792 ]; then
            mv "$plugin.new" "$plugin"
            return
        fi
    fi
    rm -f "$plugin.new" "$plugin"
    plugin=
    echo "Note: Codex's voice may stop after a few seconds on this box. The fix for that is only for Ubuntu 24.04 on arm64."
}

