#!/bin/sh
# Install recmic udev rules and grant the invoking user access.
# Run via: pkexec ./scripts/install-udev.sh <username>   (or sudo, from a terminal)
set -eu

here=$(cd "$(dirname "$0")/.." && pwd)
target=${1:?usage: install-udev.sh <username>}   # never trust $USER here: pkexec makes it root

install -D -m 0644 "$here/udev/99-recmic.rules" /etc/udev/rules.d/99-recmic.rules
usermod -aG input "$target"
udevadm control --reload
udevadm trigger

echo "installed /etc/udev/rules.d/99-recmic.rules; added $target to group input"
echo "re-plug the DR Series; log out/in once for the input group (uinput)"
