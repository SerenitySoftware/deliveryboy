#!/bin/sh
# Download published release assets and run test-install.sh on this machine.
#   test-install-published.sh NEW_VERSION [OLD_VERSION]
set -eu
new=${1:?usage: test-install-published.sh NEW_VERSION [OLD_VERSION]}
old=${2:-}
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT HUP INT TERM
base=https://github.com/SerenitySoftware/deliveryboy/releases/download

fetch() { # version dir
  mkdir -p "$2"
  curl -fsSL -o "$2/SHA256SUMS" "$base/v$1/SHA256SUMS"
  for name in $(awk '{print $2}' "$2/SHA256SUMS"); do
    # Only the host and Windows archives are needed.
    case "$name" in
      *windows*|*"$(uname -s | tr A-Z a-z | sed 's/darwin/apple-darwin/;s/linux/unknown-linux-gnu/')"*) ;;
      *) continue ;;
    esac
    curl -fsSL -o "$2/$name" "$base/v$1/$name"
  done
}

fetch "$new" "$work/new"
if [ -n "$old" ]; then
  fetch "$old" "$work/old"
  "$here/test-install.sh" "$new" "$work/new" "$old" "$work/old"
else
  "$here/test-install.sh" "$new" "$work/new"
fi
