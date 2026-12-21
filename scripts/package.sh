#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

SKIP_BUILD=0
if [ "${1:-}" = "--skip-build" ]; then
    SKIP_BUILD=1
fi
if [ "$SKIP_BUILD" -eq 0 ]; then
    cargo build --release --bins
fi

VERSION="$(sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' Cargo.toml | head -n1)"
VERSION="${VERSION:-0.1.0}"

case "$(uname -s)" in
    Darwin*) PLATFORM="macos-$(uname -m)" ;;
    MINGW*|MSYS*|CYGWIN*) PLATFORM="windows-$(uname -m)" ; SUFFIX=".exe" ;;
    *) PLATFORM="linux-$(uname -m)" ;;
esac
SUFFIX="${SUFFIX:-}"

BINARIES=(remove1c-server gui dt_info cd1info cd1write cd1config meta_info load_demo loop_check)
STAGE_NAME="remove-1c-${VERSION}-${PLATFORM}"
STAGE_DIR="dist/${STAGE_NAME}"
mkdir -p "$STAGE_DIR"

copied=0
for name in "${BINARIES[@]}"; do
    src="target/release/${name}${SUFFIX}"
    if [ -f "$src" ]; then
        cp "$src" "$STAGE_DIR/${name}${SUFFIX}"
        copied=$((copied + 1))
    else
        echo "skip (not built): ${name}${SUFFIX}"
    fi
done
if [ "$copied" -eq 0 ]; then
    echo "no release binaries found in target/release" >&2
    exit 1
fi

for doc in README-RUST.md ARCHITECTURE-RUST.md CHECKLIST.md; do
    if [ -f "$doc" ]; then
        cp "$doc" "$STAGE_DIR/$doc"
    fi
done

ARCHIVE="dist/${STAGE_NAME}.tar.gz"
tar -czf "$ARCHIVE" -C dist "$STAGE_NAME"
echo "packaged ${copied} binaries -> ${ARCHIVE}"
