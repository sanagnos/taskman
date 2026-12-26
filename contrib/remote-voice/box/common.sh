# Put in front of each script here, with plugin.sh, when it's sent to the box. For sh, not bash.
set -eu
umask 077
d=${HOME:?}/.voice-test
s=; [ "$(id -u)" = 0 ] || s=sudo
# Names as name:architecture, so that apt's and dpkg's compare. Half-installed ones count.
named() { sed "s/:all\$//; /:/!s/\$/:$(dpkg --print-architecture)/" | LC_ALL=C sort -u; }
installed() { dpkg-query -W -f '${db:Status-Abbrev} ${Package}:${Architecture}\n' | sed -n '/^.[nc]/!s/^.* //p' | named; }
same() { cmp -s "$1" "$2"; }

