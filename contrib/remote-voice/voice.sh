#!/bin/bash
# Lends this Mac's microphone and speakers to a remote Linux box over SSH, for /voice in Claude Code
# or Codex there. Run it on the Mac. BOX is what you'd type after `ssh`: a name, user@address, options.
#
#   voice.sh BOX               open the microphone to the box, until ctrl+c; sets both up the first time
#   voice.sh --hours N BOX     the same, but closing after N hours rather than 8
#   voice.sh test              (second window, while it's open) record 5 seconds on the box and play them
#   voice.sh codex-fix BOX     optional: a corrected copy of the box's sound plugin, for Codex
#   voice.sh undo              remove everything, from every box and this Mac
#   voice.sh undo BOX          remove it from that box only
#   voice.sh undo --forget BOX forget a box that's gone, without reaching it
#
# --separate before BOX, the first time: compile PulseAudio apart from your Homebrew.
# --keep-packages after undo: leave the packages that were installed.
set -euo pipefail
umask 077

HERE=$(cd "$(dirname "$0")" && pwd)
. "$HERE/mac/common.sh"
. "$HERE/mac/install.sh"
. "$HERE/mac/open.sh"
. "$HERE/mac/undo.sh"

usage() { sed -n '2,15s/^# \{0,1\}//p' "$HERE/voice.sh"; exit 2; }

[ "$(uname)" = Darwin ] || die "run this on the Mac, not on the box."
hours=8 separate= keep= forget=
cmd=open
case ${1:-} in
    test | codex-fix | undo) cmd=$1; shift ;;
    '' | help | -h | --help) usage ;;
esac
while [ $# -gt 0 ]; do
    case $1 in
        --hours) hours=${2:-}; shift; [ $# -eq 0 ] || shift ;;
        --separate) separate=1; shift ;;
        --keep-packages) keep=keep-packages; shift ;;
        --forget) forget=1; shift ;;
        --*) usage ;;
        *) break ;;
    esac
done
case $hours in '' | *[!0-9]* | 0*) die "--hours takes a whole number, 1 or more." ;; esac
LIMIT=${VOICE_TEST_SECONDS:-$((hours * 3600))}
BOX=("$@")

own_folder
case $cmd in
    open)
        [ $# -gt 0 ] || usage
        if is_open; then die "it's already open in another window."; fi
        # The box first: it's quick to say no, and the Mac's part can take long.
        set_up_box
        set_up_mac "$separate"
        open_it
        ;;
    test)
        is_open && [ -f "$D/open-box" ] || die "open it first: voice.sh BOX, in another window."
        read_box "$D/open-box"
        run_on_box test
        ;;
    codex-fix)
        [ $# -gt 0 ] || usage
        set_up_box
        run_on_box codex-fix
        ;;
    undo) undo ;;
esac
