#!/bin/sh
# Clean-machine install test for a released `deliver` archive.
#
#   test-install.sh NEW_VERSION NEW_DIST_DIR [OLD_VERSION OLD_DIST_DIR]
#
# A DIST_DIR holds the release assets (deliveryboy-VERSION-TARGET.tar.gz or .zip
# and SHA256SUMS). The script never touches the real HOME or PATH: everything
# is installed under a throwaway prefix that is removed on exit.
#
# Checks: checksum (and that a tampered archive is refused), install,
# `deliver --version`, validate (good and bad config), plan, upgrade from the
# old version, uninstall, and no files left behind. The Windows zip is checked
# for checksum, contents and an executable header; it cannot be run here.
set -eu

new_version=${1:?usage: test-install.sh NEW_VERSION NEW_DIST_DIR [OLD_VERSION OLD_DIST_DIR]}
new_dist=${2:?usage: test-install.sh NEW_VERSION NEW_DIST_DIR [OLD_VERSION OLD_DIST_DIR]}
old_version=${3:-}
old_dist=${4:-}
[ -z "$old_version" ] || [ -n "$old_dist" ] || { echo "OLD_DIST_DIR is required with OLD_VERSION" >&2; exit 2; }

case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) target=aarch64-apple-darwin ;;
  Darwin-x86_64) target=x86_64-apple-darwin ;;
  Linux-aarch64|Linux-arm64) target=aarch64-unknown-linux-gnu ;;
  Linux-x86_64) target=x86_64-unknown-linux-gnu ;;
  *) echo "unsupported host: $(uname -s)-$(uname -m)" >&2; exit 2 ;;
esac

sandbox=$(mktemp -d)
trap 'rm -rf "$sandbox"' EXIT HUP INT TERM
home="$sandbox/home"
prefix="$home/.local"
mkdir -p "$home" "$prefix/bin"
passed=0

ok() { passed=$((passed + 1)); echo "ok - $*"; }
fail() { echo "FAIL - $*" >&2; exit 1; }

sha_check() { # dist archive-name
  entry=$(awk -v n="$2" '$2 == n { print $1 }' "$1/SHA256SUMS")
  [ -n "$entry" ] || return 1
  actual=$(shasum -a 256 "$1/$2" | awk '{print $1}')
  [ "$entry" = "$actual" ]
}

install_version() { # version dist
  archive="deliveryboy-$1-$target.tar.gz"
  [ -s "$2/$archive" ] || fail "missing $2/$archive"
  sha_check "$2" "$archive" || fail "checksum mismatch for $archive"
  unpack="$sandbox/unpack-$1"
  rm -rf "$unpack" && mkdir -p "$unpack"
  tar -C "$unpack" -xzf "$2/$archive"
  install -m 0755 "$unpack/deliveryboy-$1-$target/deliver" "$prefix/bin/deliver"
}

deliver() { HOME="$home" PATH="$prefix/bin:/usr/bin:/bin" deliver_bin "$@"; }
deliver_bin() { "$prefix/bin/deliver" "$@"; }

expect_version() {
  out=$(deliver --version)
  [ "$out" = "deliver $1" ] || fail "--version printed '$out', wanted 'deliver $1'"
}

# 1. A damaged archive must be refused.
cp "$new_dist/deliveryboy-$new_version-$target.tar.gz" "$sandbox/tampered.tar.gz"
printf 'x' >> "$sandbox/tampered.tar.gz"
mkdir "$sandbox/tamper-dist"
mv "$sandbox/tampered.tar.gz" "$sandbox/tamper-dist/deliveryboy-$new_version-$target.tar.gz"
cp "$new_dist/SHA256SUMS" "$sandbox/tamper-dist/"
if sha_check "$sandbox/tamper-dist" "deliveryboy-$new_version-$target.tar.gz"; then
  fail "tampered archive passed the checksum"
fi
ok "tampered archive is refused"

# 2. Optional old version first, so the next install is an upgrade.
if [ -n "$old_version" ]; then
  install_version "$old_version" "$old_dist"
  expect_version "$old_version"
  ok "old version $old_version installs and reports its version"
fi

# 3. Install (or upgrade to) the new version.
install_version "$new_version" "$new_dist"
expect_version "$new_version"
if [ -n "$old_version" ]; then ok "upgrade $old_version -> $new_version reports the new version"
else ok "clean install of $new_version reports its version"; fi

# 4. validate and plan in a clean repository.
work="$sandbox/repo"
mkdir "$work"
(cd "$work" && git init -q . 2>/dev/null) || true
cat > "$work/.deliver.yml" <<'EOF'
version: 1
app: install-smoke
defaults:
  target: here
targets:
  here:
    method: local
    dir: .
services:
  cli:
    deployer: commands
    config:
      steps:
        - command: "true"
EOF
(cd "$work" && deliver validate >"$sandbox/validate.out" 2>&1) || { cat "$sandbox/validate.out" >&2; fail "validate rejected a good config"; }
grep -q "^OK — install-smoke" "$sandbox/validate.out" || fail "validate did not print OK"
ok "validate accepts a good config"
(cd "$work" && deliver plan >"$sandbox/plan.out" 2>&1) || { cat "$sandbox/plan.out" >&2; fail "plan failed"; }
grep -q 'Plan (nothing is executed)' "$sandbox/plan.out" || fail "plan did not print the plan"
ok "plan prints the plan and executes nothing"
echo 'bad: [' > "$work/bad.yml"
if (cd "$work" && deliver validate --config bad.yml >"$sandbox/bad.out" 2>&1); then fail "validate accepted a broken config"; fi
grep -q '^error:' "$sandbox/bad.out" || fail "validate gave no error message for a broken config"
ok "validate rejects a broken config with an error"
empty="$sandbox/empty"
mkdir "$empty"
if (cd "$empty" && deliver validate >/dev/null 2>&1); then fail "validate passed with no config"; fi
ok "validate fails clearly with no config"

# 5. Uninstall.
rm -f "$prefix/bin/deliver"
[ ! -e "$prefix/bin/deliver" ] || fail "deliver is still installed"
if env PATH="$prefix/bin:/usr/bin:/bin" sh -c "command -v deliver" >/dev/null 2>&1; then fail "deliver still resolves after uninstall"; fi
leftovers=$(find "$home" -mindepth 1 ! -path "$prefix" ! -path "$prefix/bin" | head -5)
[ -z "$leftovers" ] || fail "files left in HOME after uninstall: $leftovers"
ok "uninstall removes the binary and leaves nothing in HOME"

# 6. Windows archive: it cannot run here, so check what can be checked.
win="deliveryboy-$new_version-x86_64-pc-windows-gnu.zip"
if [ -s "$new_dist/$win" ]; then
  sha_check "$new_dist" "$win" || fail "checksum mismatch for $win"
  unzip -Z1 "$new_dist/$win" | grep -Fx deliver.exe >/dev/null || fail "$win has no deliver.exe"
  unzip -p "$new_dist/$win" deliver.exe | head -c 2 | grep -q '^MZ' || fail "deliver.exe is not a Windows executable"
  ok "Windows zip: checksum, deliver.exe present, Windows executable header (not run)"
else
  echo "skip - $win not in $new_dist"
fi

echo "all $passed checks passed on $target"
