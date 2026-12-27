#!/bin/sh
# Build the release binary for older Linux systems.
# Zig links against an old glibc, so the archive also runs on Debian 10+,
# Ubuntu 20.04+ and RHEL 8+ and not only on the system that built it.
set -eu

target=${1:?usage: build-linux.sh TARGET}
glibc=2.28
case "$target" in
  x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu) ;;
  *) echo "unsupported Linux release target: $target" >&2; exit 2 ;;
esac

cd "$(dirname "$0")/.."
# Install only these two tools, not everything in mise.toml.
mise install zig@0.16.0 github:rust-cross/cargo-zigbuild@0.23.4
MISE_AUTO_INSTALL=false MISE_EXEC_AUTO_INSTALL=false \
  mise x zig@0.16.0 github:rust-cross/cargo-zigbuild@0.23.4 -- \
  cargo zigbuild --locked --release --target "$target.$glibc"

binary="${CARGO_TARGET_DIR:-target}/$target/release/repot"
newest=$(readelf --version-info "$binary" | grep -o 'GLIBC_[0-9.]*' | sed 's/GLIBC_//' | LC_ALL=C sort -Vu | tail -n 1)
if [ -z "$newest" ] || [ "$(printf '%s\n' "$newest" "$glibc" | LC_ALL=C sort -V | tail -n 1)" != "$glibc" ]; then
  echo "$binary needs glibc ${newest:-unknown}; expected $glibc or older" >&2
  exit 1
fi
echo "Built $binary; it needs glibc $newest"
