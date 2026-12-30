#!/bin/sh
# Build the release binary and print its size and SHA256.
# On Linux/musl it links statically (crt-static): one portable file.
set -eu
cd "$(dirname "$0")/.."
if [ "$(uname -s)" = "Linux" ]; then
  RUSTFLAGS="-C target-feature=+crt-static" cargo build --release
else
  cargo build --release
fi
BIN="target/release/youtube-cli"
ls -l "$BIN"
sha256sum "$BIN" 2>/dev/null || shasum -a 256 "$BIN"
"$BIN" --version
