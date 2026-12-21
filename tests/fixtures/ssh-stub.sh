#!/bin/sh
# A stand-in for ssh in unit tests: notes its arguments in ssh.log beside it, one a line, and exits
# with the code in ssh.exit beside it, 0 when there's none.
dir=$(dirname "$0")
for a in "$@"; do printf '%s\n' "$a"; done >"$dir/ssh.log"
[ ! -f "$dir/ssh.exit" ] || exit "$(cat "$dir/ssh.exit")"
exit 0
