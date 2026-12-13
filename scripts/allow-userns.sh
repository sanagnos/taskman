#!/bin/sh
# For CI: lets bubblewrap make the user namespaces sandboxed sessions' jail needs, where Ubuntu's
# AppArmor restricts them (24.04 and later), then checks it can, so a runner that can't fails
# here, by name, rather than in the jail's tests.
set -eu
key=kernel.apparmor_restrict_unprivileged_userns
if [ "$(sysctl -n "$key" 2>/dev/null || echo 0)" != 0 ]; then
  sudo sysctl -w "$key=0"
fi
bwrap --version
bwrap --unshare-all --unshare-user --disable-userns --ro-bind /usr /usr --symlink usr/bin /bin \
  --symlink usr/lib /lib --symlink usr/lib64 /lib64 --proc /proc --dev /dev -- /bin/true
echo "bubblewrap makes its namespaces here"
