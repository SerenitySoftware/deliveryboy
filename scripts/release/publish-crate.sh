#!/bin/sh
set -eu

if [ -z "${CARGO_TARGET_DIR:-}" ]; then
  case "$(uname -s)" in
    Darwin) CARGO_TARGET_DIR="$HOME/Library/Caches/deliveryboy-release-target" ;;
    *) CARGO_TARGET_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/deliveryboy-release-target" ;;
  esac
fi
export CARGO_TARGET_DIR

version=${1:?usage: publish-crate.sh VERSION}
url="https://crates.io/api/v1/crates/deliveryboy/${version}"
agent="deliveryboy-release/${version} (https://github.com/SerenitySoftware/deliveryboy)"
status=$(curl -sS -A "$agent" -o /dev/null -w '%{http_code}' "$url")

case "$status" in
  200)
    echo "deliveryboy $version is already on crates.io"
    ;;
  404)
    # .deliver.yml already ran `cargo publish --dry-run --locked` on this commit.
    cargo publish --locked --no-verify
    ;;
  *)
    echo "crates.io returned HTTP $status while checking deliveryboy $version" >&2
    exit 1
    ;;
esac
