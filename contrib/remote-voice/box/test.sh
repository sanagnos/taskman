# Records on the box and plays it back, to check the sound without Claude.

f=$d/test.wav
trap 'rm -f "$f"' EXIT
echo "Speak now: recording 5 seconds..."
arecord -q -d 5 -f S16_LE -r 16000 -c 1 "$f" || { echo "arecord failed (message above)."; exit 1; }
echo "Playing it back on the Mac..."
aplay -q "$f" || { echo "aplay failed (message above)."; exit 1; }
if rec -q -n trim 0 1; then echo "SoX can record too."; else echo "SoX can't record (message above)."; fi
echo "Did you hear yourself? The recording is deleted now."
