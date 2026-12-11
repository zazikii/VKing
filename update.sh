#!/usr/bin/env bash
# Fast updater for VKing: pulls latest commits, rebuilds release binary,
# and reinstalls ~/.local/bin/vking + desktop icon/entry.

set -euo pipefail

readonly APP_NAME="VKing"
readonly BIN_NAME="vking"

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
INSTALL_DIR="${HOME}/.local/bin"
RUN_SYSTEM=0
RUN_CHECKS=0
FORCE_REBUILD=0

usage() {
    cat <<EOF
${APP_NAME} updater

USAGE:
  ./update.sh [OPTIONS]

OPTIONS:
  --system          Also re-run system setup (packages, libvirt, firewall, btrfs) via setup.sh
  --check           Run cargo fmt, clippy (-D warnings), and tests before installing
  --force           Rebuild and reinstall even if git is already up to date
  --prefix <DIR>    Install binary into DIR (default: ~/.local/bin)
  -h, --help        Show this help
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --system)
            RUN_SYSTEM=1
            shift
            ;;
        --check)
            RUN_CHECKS=1
            shift
            ;;
        --force)
            FORCE_REBUILD=1
            shift
            ;;
        --prefix)
            [[ $# -ge 2 ]] || { echo "error: --prefix requires a directory" >&2; exit 2; }
            INSTALL_DIR="$2"
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "error: unknown option '$1' (try --help)" >&2
            exit 2
            ;;
    esac
done

log()  { printf '\033[1;34m[%s]\033[0m %s\n' "${APP_NAME}" "$*"; }
warn() { printf '\033[1;33m[%s WARN]\033[0m %s\n' "${APP_NAME}" "$*" >&2; }
err()  { printf '\033[1;31m[%s ERROR]\033[0m %s\n' "${APP_NAME}" "$*" >&2; }

if [[ "${EUID}" -eq 0 ]]; then
    err "Do not run this script as root. Run it as your regular user."
    exit 1
fi

cd "${SCRIPT_DIR}"

OLD_REV="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
OLD_FULL="$(git rev-parse HEAD 2>/dev/null || true)"

log "Pulling latest ${APP_NAME} changes..."
git pull --ff-only

NEW_REV="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
NEW_FULL="$(git rev-parse HEAD 2>/dev/null || true)"

if [[ "${RUN_SYSTEM}" -eq 1 ]]; then
    log "Running full system setup + release install via setup.sh..."
    exec "${SCRIPT_DIR}/setup.sh" --prefix "${INSTALL_DIR}"
fi

SETUP_CHANGED=0
if [[ -n "${OLD_FULL}" && -n "${NEW_FULL}" && "${OLD_FULL}" != "${NEW_FULL}" ]]; then
    if git diff --name-only "${OLD_FULL}" "${NEW_FULL}" | grep -qx 'setup.sh'; then
        SETUP_CHANGED=1
    fi
fi

if [[ "${OLD_FULL}" == "${NEW_FULL}" && "${FORCE_REBUILD}" -eq 0 && -x "${INSTALL_DIR}/${BIN_NAME}" ]]; then
    log "Already up to date at ${NEW_REV}. Pass --force to rebuild anyway."
    exit 0
fi

if [[ "${OLD_REV}" != "${NEW_REV}" ]]; then
    log "Updated ${OLD_REV} -> ${NEW_REV}:"
    git --no-pager log --oneline "${OLD_FULL}..${NEW_FULL}" || true
fi

if [[ "${RUN_CHECKS}" -eq 1 ]]; then
    log "Running fmt, clippy, and tests..."
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace
fi

log "Building ${APP_NAME} (release)..."
cargo build --release --bin "${BIN_NAME}"

mkdir -p "${INSTALL_DIR}"
install -Dm755 "${SCRIPT_DIR}/target/release/${BIN_NAME}" "${INSTALL_DIR}/${BIN_NAME}"

# Refresh icon and desktop entry if present.
ICON_SRC="${SCRIPT_DIR}/crates/app/assets/vking-logo.png"
ICON_DIR="${HOME}/.local/share/icons/hicolor/512x512/apps"
APP_DIR="${HOME}/.local/share/applications"
mkdir -p "${ICON_DIR}" "${APP_DIR}"
if [[ -f "${ICON_SRC}" ]]; then
    install -Dm644 "${ICON_SRC}" "${ICON_DIR}/${BIN_NAME}.png"
fi
cat > "${APP_DIR}/${BIN_NAME}.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=${APP_NAME}
Comment=Fast native KVM/QEMU virtual machine manager
Exec=${INSTALL_DIR}/${BIN_NAME}
Icon=${BIN_NAME}
Terminal=false
Categories=System;Emulator;
StartupNotify=true
EOF

log "Installed ${APP_NAME} (${NEW_REV}) -> ${INSTALL_DIR}/${BIN_NAME}"

if [[ "${SETUP_CHANGED}" -eq 1 ]]; then
    warn "setup.sh changed in this update. Run './update.sh --system' if you want to apply new host/firewall/libvirt setup steps."
fi

if pgrep -x "${BIN_NAME}" >/dev/null 2>&1; then
    warn "${BIN_NAME} is currently running — close and reopen it to use the updated version."
fi
