#!/bin/sh
# For CI runners only: it weakens the machine's settings, turning off the AppArmor restriction on
# unprivileged user namespaces (Ubuntu 24.04 and later) for the whole machine. It refuses to run
# unless CI is set. Lets bubblewrap make the user namespaces sandboxed sessions' jail needs, then
# checks it can, so a runner that can't fails here, by name, rather than in the jail's tests.
set -eu
if [ -z "${CI:-}" ]; then
  echo "allow-userns.sh is for CI runners only: it changes this machine's settings" >&2
  exit 2
fi
key=kernel.apparmor_restrict_unprivileged_userns
if [ "$(sysctl -n "$key" 2>/dev/null || echo 0)" != 0 ]; then
  sudo sysctl -w "$key=0"
fi
bwrap --version
bwrap --unshare-all --unshare-user --disable-userns --ro-bind /usr /usr --symlink usr/bin /bin \
  --symlink usr/lib /lib --symlink usr/lib64 /lib64 --proc /proc --dev /dev -- /bin/true
echo "bubblewrap makes its namespaces here"
