#!/bin/sh
# A stand-in for ssh-keygen in unit tests, so none depends on the machine's ssh: writes a made-up
# key pair where `-f` says, and logs its arguments to `keygen.log` beside it.
echo "$*" >>"$(dirname "$0")/keygen.log"
while [ $# -gt 1 ]; do [ "$1" = -f ] && f=$2; shift; done
umask 077
echo "PRIVATE KEY FOR TESTS" >"$f"
echo "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIKeyForTestsOnlyKeyForTestsOnlyKeyForTestsOn taskman-remote" >"$f.pub"
