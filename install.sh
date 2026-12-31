#!/usr/bin/env sh
set -eu

REPO="Vishal-770/agy-observer"
INSTALL_DIR="${AGY_OBSERVER_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${AGY_OBSERVER_VERSION:-latest}"

OS="$(uname -s)"
ARCH="$(uname -m)"

case "${OS}:${ARCH}" in
  Linux:x86_64|Linux:amd64)
    ASSET="agy-observer-linux-x86_64"
    ;;
  Darwin:arm64|Darwin:aarch64)
    ASSET="agy-observer-macos-arm64"
    ;;
  *)
    echo "error: unsupported platform ${OS}/${ARCH} (prebuilt binaries: Linux x86_64, macOS arm64)" >&2
    exit 1
    ;;
esac

if [ "$VERSION" = "latest" ]; then
  BASE_URL="https://github.com/${REPO}/releases/latest/download"
else
  BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT INT TERM

echo "Downloading ${ASSET}..."
curl --proto '=https' --tlsv1.2 -fsSL "${BASE_URL}/${ASSET}" -o "${TMP_DIR}/${ASSET}"
curl --proto '=https' --tlsv1.2 -fsSL "${BASE_URL}/SHA256SUMS.txt" -o "${TMP_DIR}/SHA256SUMS.txt"

EXPECTED="$(awk -v f="${ASSET}" '$2 == f || $2 == "*" f { print $1; exit }' "${TMP_DIR}/SHA256SUMS.txt")"
if [ -z "$EXPECTED" ]; then
  echo "error: checksum for ${ASSET} not found in SHA256SUMS.txt" >&2
  exit 1
fi

if command -v sha256sum >/dev/null 2>&1; then
  ACTUAL="$(sha256sum "${TMP_DIR}/${ASSET}" | awk '{ print $1 }')"
elif command -v shasum >/dev/null 2>&1; then
  ACTUAL="$(shasum -a 256 "${TMP_DIR}/${ASSET}" | awk '{ print $1 }')"
else
  echo "error: neither sha256sum nor shasum found to verify download" >&2
  exit 1
fi

if [ "$ACTUAL" != "$EXPECTED" ]; then
  echo "error: SHA-256 mismatch for ${ASSET} (expected ${EXPECTED}, got ${ACTUAL})" >&2
  exit 1
fi

mkdir -p "$INSTALL_DIR"
chmod +x "${TMP_DIR}/${ASSET}"
STAGE="${INSTALL_DIR}/.agy-observer.$$.tmp"
cp "${TMP_DIR}/${ASSET}" "$STAGE"
chmod +x "$STAGE"
mv -f "$STAGE" "${INSTALL_DIR}/agy-observer"

echo "Installed agy-observer to ${INSTALL_DIR}/agy-observer"
"${INSTALL_DIR}/agy-observer" install-plugin

case ":${PATH}:" in
  *":${INSTALL_DIR}:"*) ;;
  *)
    echo ""
    echo "Note: add ${INSTALL_DIR} to your PATH to run 'agy-observer update' from any terminal:"
    echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
    ;;
esac

echo ""
echo "Done! Open Antigravity -> Plugins / Customizations and enable AGY Observer."
