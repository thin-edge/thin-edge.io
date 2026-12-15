#!/usr/bin/env bash
# Installs a pinned nfpm release binary, verified against the release checksums.
# CI uses the prebuilt binary rather than `go install`, which builds nfpm from
# source and fails whenever the Go module proxy or checksum database is slow.
#
# Usage: ci/install_nfpm.sh [INSTALL_DIR]
# INSTALL_DIR defaults to ~/.local/bin. Set NFPM_VERSION to override the version.
set -euo pipefail

VERSION="${NFPM_VERSION:-2.49.0}"
INSTALL_DIR="${1:-$HOME/.local/bin}"

ARCH="$(uname -m)"
case "$ARCH" in
    aarch64) ARCH=arm64 ;;
esac
ASSET="nfpm_${VERSION}_$(uname -s)_${ARCH}.tar.gz"
BASE_URL="https://github.com/goreleaser/nfpm/releases/download/v${VERSION}"

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

download() {
    curl -fsSL --retry 5 --retry-all-errors -o "$TMP_DIR/$1" "$BASE_URL/$1"
}
download "$ASSET"
download checksums.txt

(cd "$TMP_DIR" && grep " ${ASSET}\$" checksums.txt | shasum -a 256 -c -)

mkdir -p "$INSTALL_DIR"
tar -xzf "$TMP_DIR/$ASSET" -C "$INSTALL_DIR" nfpm
"$INSTALL_DIR/nfpm" --version
