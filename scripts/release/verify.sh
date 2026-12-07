#!/bin/sh
set -eu

if [ -z "${CARGO_TARGET_DIR:-}" ]; then
  case "$(uname -s)" in
    Darwin) CARGO_TARGET_DIR="$HOME/Library/Caches/deliveryboy-release-target" ;;
    *) CARGO_TARGET_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/deliveryboy-release-target" ;;
  esac
fi
export CARGO_TARGET_DIR

package_id=$(cargo pkgid)
version=${package_id##*#}
version=${version##*@}
tag="v${version}"
url="https://crates.io/api/v1/crates/deliveryboy/${version}"
agent="deliveryboy-release/${version} (https://github.com/SerenitySoftware/deliveryboy)"

status=$(curl -sS -A "$agent" -o /dev/null -w '%{http_code}' "$url")
if [ "$status" != 200 ]; then
  echo "deliveryboy $version is not visible on crates.io (HTTP $status)" >&2
  exit 1
fi

is_draft=$(gh release view "$tag" --repo SerenitySoftware/deliveryboy --json isDraft --jq .isDraft)
if [ "$is_draft" != false ]; then
  echo "GitHub release $tag is still a draft" >&2
  exit 1
fi

asset_count=$(gh release view "$tag" --repo SerenitySoftware/deliveryboy --json assets --jq '.assets | length')
if [ "$asset_count" -lt 6 ]; then
  echo "GitHub release $tag has only $asset_count assets" >&2
  exit 1
fi

install_root=$(mktemp -d)
trap 'rm -rf "$install_root"' EXIT HUP INT TERM
release_root="$install_root/release"
mkdir "$release_root"
gh release download "$tag" --repo SerenitySoftware/deliveryboy --dir "$release_root"
scripts/release/check-artifacts.sh "$version" "$release_root"

os=$(uname -s)
arch=$(uname -m)
case "$os:$arch" in
  Darwin:arm64|Darwin:aarch64) host_target="aarch64-apple-darwin" ;;
  Darwin:x86_64) host_target="x86_64-apple-darwin" ;;
  Linux:arm64|Linux:aarch64) host_target="aarch64-unknown-linux-gnu" ;;
  Linux:x86_64|Linux:amd64) host_target="x86_64-unknown-linux-gnu" ;;
  *)
    echo "unsupported host platform for archive check: $os $arch" >&2
    exit 1
    ;;
esac

archive_name="deliveryboy-$version-$host_target"
extract_root="$install_root/extract"
mkdir "$extract_root"
tar -C "$extract_root" -xzf "$release_root/$archive_name.tar.gz"
installed_version=$("$extract_root/$archive_name/deliver" --version)
printf '%s\n' "$installed_version"
if [ "$installed_version" != "deliver $version" ]; then
  echo "unexpected deliver --version output: $installed_version (expected: deliver $version)" >&2
  exit 1
fi

echo "deliveryboy $version is published, checksummed, and runs deliver from the release archive"
