# Put in front of each script here, with plugin.sh, when it's sent to the box. For sh, not bash.
set -eu
umask 077
d=${HOME:?}/.voice-test
s=; [ "$(id -u)" = 0 ] || s=sudo
# Names as name:architecture, so that apt's and dpkg's compare. Half-installed ones count.
named() { sed "s/:all\$//; /:/!s/\$/:$(dpkg --print-architecture)/" | LC_ALL=C sort -u; }
installed() { dpkg-query -W -f '${db:Status-Abbrev} ${Package}:${Architecture}\n' | sed -n '/^.[nc]/!s/^.* //p' | named; }
want="pulseaudio-utils alsa-utils sox libsox-fmt-pulse libasound2-plugins"
# The settings files, NAME here and FILE where programs read it. A new one is kept as NAME.new until
# it's in place, so that one cut off part-way is still known as ours.
ours() { cmp -s "$2" "$d/$1" || cmp -s "$2" "$d/$1.new"; } # NAME FILE
put() { cp "$d/$1.new" "$2"; mv "$d/$1.new" "$d/$1"; } # NAME FILE

