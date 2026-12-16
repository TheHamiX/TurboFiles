#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 TheHamiX <https://github.com/TheHamiX/TurboFiles>
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="1.3.0-turbo.1"
PROFILE="release"
SKIP_BUILD=0
INSTALL=0

usage() {
  cat <<'EOF'
Usage: scripts/build-appimage.sh [options]

Options:
  --version <ver>       Version string for output filename (default: 1.3.0-turbo.1)
  --profile <profile>   Cargo profile: release (default) or fast
  --skip-build          Reuse existing target/<profile>/rustyfiles binary
  --install             Install TurboFiles.AppImage, symlink, icons, and .desktop launcher for current user
  -h, --help            Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --version)
      VERSION="${2:?missing value for --version}"
      shift 2
      ;;
    --profile)
      PROFILE="${2:?missing value for --profile}"
      shift 2
      ;;
    --skip-build)
      SKIP_BUILD=1
      shift
      ;;
    --install)
      INSTALL=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

case "${PROFILE}" in
  release|fast) ;;
  *)
    echo "Unsupported profile '${PROFILE}'. Use 'release' or 'fast'." >&2
    exit 1
    ;;
esac

cd "${ROOT}"

if [[ "${SKIP_BUILD}" -eq 0 ]]; then
  echo "==> Building TurboFiles (${PROFILE})..."
  if [[ "${PROFILE}" == "release" ]]; then
    cargo build --release -p rf-app --bin rustyfiles
  else
    cargo build --profile "${PROFILE}" -p rf-app --bin rustyfiles
  fi
fi

BIN_PATH="${ROOT}/target/${PROFILE}/rustyfiles"
if [[ ! -x "${BIN_PATH}" ]]; then
  echo "Expected binary not found or not executable: ${BIN_PATH}" >&2
  exit 1
fi

CACHE_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/turbofiles-build"
APPIMAGETOOL="${CACHE_DIR}/appimagetool-x86_64.AppImage"
APPIMAGETOOL_URL="https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage"

mkdir -p "${CACHE_DIR}"
if [[ ! -x "${APPIMAGETOOL}" ]]; then
  echo "==> Downloading appimagetool-x86_64.AppImage..."
  curl -fsSL -L "${APPIMAGETOOL_URL}" -o "${APPIMAGETOOL}.tmp"
  chmod +x "${APPIMAGETOOL}.tmp"
  mv "${APPIMAGETOOL}.tmp" "${APPIMAGETOOL}"
fi

DIST_DIR="${ROOT}/dist"
APPDIR="${DIST_DIR}/AppDir"
OUT_NAME="TurboFiles-${VERSION}-x86_64.AppImage"
OUT_PATH="${DIST_DIR}/${OUT_NAME}"
SHA_PATH="${OUT_PATH}.sha256"

cleanup() {
  rm -rf "${APPDIR}"
}
trap cleanup EXIT

rm -rf "${APPDIR}"
mkdir -p \
  "${APPDIR}/usr/bin" \
  "${APPDIR}/usr/share/applications" \
  "${APPDIR}/usr/share/icons/hicolor/256x256/apps" \
  "${APPDIR}/usr/share/icons/hicolor/scalable/apps"

install -m 0755 "${BIN_PATH}" "${APPDIR}/usr/bin/turbofiles"
install -m 0644 "${ROOT}/packaging/linux/turbofiles.desktop" "${APPDIR}/turbofiles.desktop"
install -m 0644 "${ROOT}/packaging/linux/turbofiles.desktop" "${APPDIR}/usr/share/applications/turbofiles.desktop"
install -m 0644 "${ROOT}/crates/rf-app/assets/rustyfiles.png" "${APPDIR}/turbofiles.png"
install -m 0644 "${ROOT}/crates/rf-app/assets/rustyfiles.png" "${APPDIR}/.DirIcon"
install -m 0644 "${ROOT}/crates/rf-app/assets/rustyfiles.png" "${APPDIR}/usr/share/icons/hicolor/256x256/apps/turbofiles.png"
install -m 0644 "${ROOT}/crates/rf-app/assets/rustyfiles.svg" "${APPDIR}/usr/share/icons/hicolor/scalable/apps/turbofiles.svg"

cat > "${APPDIR}/AppRun" <<'EOF'
#!/bin/sh
set -eu
HERE="$(dirname "$(readlink -f "$0")")"
exec "${HERE}/usr/bin/turbofiles" "$@"
EOF
chmod 0755 "${APPDIR}/AppRun"

if command -v desktop-file-validate >/dev/null 2>&1; then
  desktop-file-validate "${APPDIR}/turbofiles.desktop"
fi

echo "==> Packaging ${OUT_PATH}..."
rm -f "${OUT_PATH}" "${SHA_PATH}"
ARCH=x86_64 "${APPIMAGETOOL}" --appimage-extract-and-run "${APPDIR}" "${OUT_PATH}"
chmod 0755 "${OUT_PATH}"

(
  cd "${DIST_DIR}"
  sha256sum "${OUT_NAME}" > "${OUT_NAME}.sha256"
)

echo "==> Built: ${OUT_PATH}"
cat "${SHA_PATH}"

if [[ "${INSTALL}" -eq 1 ]]; then
  APP_DEST_DIR="${HOME}/Applications"
  BIN_LINK_DIR="${HOME}/.local/bin"
  DESKTOP_DIR="${HOME}/.local/share/applications"
  ICON_256_DIR="${HOME}/.local/share/icons/hicolor/256x256/apps"
  ICON_SVG_DIR="${HOME}/.local/share/icons/hicolor/scalable/apps"
  INSTALLED_APPIMAGE="${APP_DEST_DIR}/TurboFiles.AppImage"
  DESKTOP_FILE="${DESKTOP_DIR}/turbofiles.desktop"

  mkdir -p "${APP_DEST_DIR}" "${BIN_LINK_DIR}" "${DESKTOP_DIR}" "${ICON_256_DIR}" "${ICON_SVG_DIR}"

  # Remove previous rustyfiles user-level install files if upgrading to TurboFiles
  rm -f \
    "${APP_DEST_DIR}/rustyfiles.AppImage" \
    "${BIN_LINK_DIR}/rustyfiles" \
    "${DESKTOP_DIR}/rustyfiles.desktop" \
    "${ICON_256_DIR}/rustyfiles.png" \
    "${ICON_SVG_DIR}/rustyfiles.svg"

  install -m 0755 "${OUT_PATH}" "${INSTALLED_APPIMAGE}"
  ln -sfn "${INSTALLED_APPIMAGE}" "${BIN_LINK_DIR}/turbofiles"
  install -m 0644 "${ROOT}/crates/rf-app/assets/rustyfiles.png" "${ICON_256_DIR}/turbofiles.png"
  install -m 0644 "${ROOT}/crates/rf-app/assets/rustyfiles.svg" "${ICON_SVG_DIR}/turbofiles.svg"

  sed "s|^Exec=.*|Exec=\"${INSTALLED_APPIMAGE}\" %U|" \
    "${ROOT}/packaging/linux/turbofiles.desktop" > "${DESKTOP_FILE}"
  chmod 0644 "${DESKTOP_FILE}"

  if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "${DESKTOP_FILE}"
  fi
  if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "${HOME}/.local/share/icons/hicolor" >/dev/null 2>&1 || true
  fi
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "${DESKTOP_DIR}" >/dev/null 2>&1 || true
  fi

  echo "==> Installed:"
  echo "    AppImage: ${INSTALLED_APPIMAGE}"
  echo "    Symlink:  ${BIN_LINK_DIR}/turbofiles"
  echo "    Desktop:  ${DESKTOP_FILE}"
fi
