#!/bin/sh
set -eu

if [ -z "${CARGO_TARGET_DIR:-}" ]; then
  case "$(uname -s)" in
    Darwin) CARGO_TARGET_DIR="$HOME/Library/Caches/deliveryboy-release-target" ;;
    *) CARGO_TARGET_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/deliveryboy-release-target" ;;
  esac
fi
export CARGO_TARGET_DIR

version=${1:?usage: checks-and-builds.sh VERSION WORK_DIR}
work=${2:?usage: checks-and-builds.sh VERSION WORK_DIR}
mkdir -p "$work"
work=$(cd "$work" && pwd)
logs=$(mktemp -d "$work/checks-and-builds.XXXXXX")
trap 'rm -rf "$logs"' 0

(
  set -e
  cargo fmt --all -- --check
  cargo clippy --all-targets --locked -- -D warnings
  cargo test --locked
) >"$logs/checks.log" 2>&1 &
checks_pid=$!

(
  set -e
  hugo --source site --minify --destination "$work/site"
  ./scripts/release/build-local.sh "$version" "$work"
) >"$logs/builds.log" 2>&1 &
builds_pid=$!

# A failed group must not skip waiting for the other group or printing its log.
status=0
wait "$checks_pid" || status=1
wait "$builds_pid" || status=1
cat "$logs/checks.log" "$logs/builds.log"
exit "$status"
