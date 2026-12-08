#!/bin/sh
set -eu

if [ -z "${CARGO_TARGET_DIR:-}" ]; then
  case "$(uname -s)" in
    Darwin) CARGO_TARGET_DIR="$HOME/Library/Caches/deliveryboy-release-target" ;;
    *) CARGO_TARGET_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/deliveryboy-release-target" ;;
  esac
fi
export CARGO_TARGET_DIR

version=${1:?usage: build-local.sh VERSION WORK_DIR}
work=${2:?usage: build-local.sh VERSION WORK_DIR}
mkdir -p "$work"
work=$(cd "$work" && pwd)
dist="$work/release"

case "$version" in
  *[!0-9A-Za-z.+-]*)
    echo "unsafe release version: $version" >&2
    exit 1
    ;;
esac

mkdir -p "$dist"
if find "$dist" -mindepth 1 -print -quit | grep -q .; then
  echo "release output already exists: $dist" >&2
  exit 1
fi

command -v cargo >/dev/null
command -v docker >/dev/null
command -v rustup >/dev/null
command -v zip >/dev/null
command -v unzip >/dev/null
docker info >/dev/null

release_toolchain=1.94.0
rustup toolchain install --profile minimal "$release_toolchain"
rustup target add --toolchain "$release_toolchain" aarch64-apple-darwin x86_64-apple-darwin
release_cargo=$(rustup which --toolchain "$release_toolchain" cargo)
release_rustc=$(rustup which --toolchain "$release_toolchain" rustc)

logs="$work/logs"
mkdir -p "$logs"

# The apt-installed cross toolchains live in locally tagged images keyed by their
# Dockerfile's checksum, so they are built once and reused even when Docker's build
# cache is cold or pruned. Release builds then only compile.
toolchain_image() {
  name=$1
  sum=$(shasum -a 256 "scripts/release/Dockerfile.toolchain-$name" | cut -c1-12)
  echo "deliveryboy-release-toolchain:$name-$(uname -m)-$sum"
}

ensure_toolchain() {
  name=$1
  platform=${2:-}
  image=$(toolchain_image "$name")
  if docker image inspect "$image" >/dev/null 2>&1; then
    echo "reusing toolchain image $image"
    return 0
  fi
  echo "building toolchain image $image"
  if [ -n "$platform" ]; then
    docker buildx build --platform "$platform" --load --tag "$image" \
      --file "scripts/release/Dockerfile.toolchain-$name" --progress plain .
  else
    docker buildx build --load --tag "$image" \
      --file "scripts/release/Dockerfile.toolchain-$name" --progress plain .
  fi
}

linux_x86_64_toolchain=$(toolchain_image linux-x86_64)
windows_toolchain=$(toolchain_image windows)

(
  echo "building macOS Apple Silicon"
  RUSTC="$release_rustc" "$release_cargo" build --release --locked --target aarch64-apple-darwin
) >"$logs/aarch64-apple-darwin.log" 2>&1 &
mac_arm64_pid=$!

(
  echo "building macOS Intel"
  RUSTC="$release_rustc" "$release_cargo" build --release --locked --target x86_64-apple-darwin
) >"$logs/x86_64-apple-darwin.log" 2>&1 &
mac_x86_64_pid=$!

(
  echo "building aarch64-unknown-linux-gnu in local Docker"
  docker buildx build \
    --platform "linux/arm64" \
    --file scripts/release/Dockerfile \
    --progress plain \
    --output "type=local,dest=$work/docker-aarch64-unknown-linux-gnu" \
    .
) >"$logs/aarch64-unknown-linux-gnu.log" 2>&1 &
linux_arm64_pid=$!

(
  ensure_toolchain linux-x86_64 linux/arm64
  echo "building x86_64-unknown-linux-gnu in local Docker"
  docker buildx build \
    --platform "linux/arm64" \
    --build-arg "TOOLCHAIN_IMAGE=$linux_x86_64_toolchain" \
    --file scripts/release/Dockerfile.linux-x86_64 \
    --progress plain \
    --output "type=local,dest=$work/docker-x86_64-unknown-linux-gnu" \
    .
) >"$logs/x86_64-unknown-linux-gnu.log" 2>&1 &
linux_x86_64_pid=$!

(
  ensure_toolchain windows
  echo "building x86_64-pc-windows-gnu in local Docker"
  docker buildx build \
    --build-arg "TOOLCHAIN_IMAGE=$windows_toolchain" \
    --file scripts/release/Dockerfile.windows \
    --progress plain \
    --output "type=local,dest=$work/docker-x86_64-pc-windows-gnu" \
    .
) >"$logs/x86_64-pc-windows-gnu.log" 2>&1 &
windows_x86_64_pid=$!

# A failed build must not skip waiting for the other builds or printing their logs.
status=0
wait "$mac_arm64_pid" || status=1
wait "$mac_x86_64_pid" || status=1
wait "$linux_arm64_pid" || status=1
wait "$linux_x86_64_pid" || status=1
wait "$windows_x86_64_pid" || status=1

cat \
  "$logs/aarch64-apple-darwin.log" \
  "$logs/x86_64-apple-darwin.log" \
  "$logs/aarch64-unknown-linux-gnu.log" \
  "$logs/x86_64-unknown-linux-gnu.log" \
  "$logs/x86_64-pc-windows-gnu.log"

if [ "$status" -ne 0 ]; then
  exit "$status"
fi

"$CARGO_TARGET_DIR/aarch64-apple-darwin/release/deliver" --version
arch -x86_64 "$CARGO_TARGET_DIR/x86_64-apple-darwin/release/deliver" --version

for spec in \
  "linux/arm64:aarch64-unknown-linux-gnu" \
  "linux/amd64:x86_64-unknown-linux-gnu"
do
  platform=${spec%%:*}
  target=${spec#*:}
  output="$work/docker-$target"
  test -x "$output/deliver"
  docker run --rm --platform "$platform" \
    --mount "type=bind,source=$output/deliver,target=/deliver,readonly" \
    debian:bookworm-slim@sha256:abd67ffcfa541b485a3dff59865ab629aa048a6c613e639d36e7456b0b229241 \
    /deliver --version
done

test -s "$work/docker-x86_64-pc-windows-gnu/deliver.exe"

package_archive() {
  target=$1
  binary=$2
  name="deliveryboy-$version-$target"
  stage="$work/package-$target"
  mkdir -p "$stage/$name"
  cp "$binary" "$stage/$name/deliver"
  cp README.md LICENSE "$stage/$name/"
  tar -C "$stage" -czf "$dist/$name.tar.gz" "$name"
}

package_archive aarch64-apple-darwin "$CARGO_TARGET_DIR/aarch64-apple-darwin/release/deliver"
package_archive x86_64-apple-darwin "$CARGO_TARGET_DIR/x86_64-apple-darwin/release/deliver"
package_archive aarch64-unknown-linux-gnu "$work/docker-aarch64-unknown-linux-gnu/deliver"
package_archive x86_64-unknown-linux-gnu "$work/docker-x86_64-unknown-linux-gnu/deliver"

stage="$work/package-x86_64-pc-windows-gnu"
mkdir -p "$stage"
cp "$work/docker-x86_64-pc-windows-gnu/deliver.exe" README.md LICENSE "$stage/"
(cd "$stage" && zip -X "$dist/deliveryboy-$version-x86_64-pc-windows-gnu.zip" deliver.exe README.md LICENSE)

(cd "$dist" && shasum -a 256 deliveryboy-*.tar.gz deliveryboy-*.zip > SHA256SUMS)
scripts/release/check-artifacts.sh "$version" "$dist"

echo "local release files are ready in $dist"
