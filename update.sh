#!/usr/bin/env bash
# Fast updater for VKing: pulls latest commits from public GitHub
# (https://github.com/zazikii/VKing.git, without changing your local origin URL),
# rebuilds the release binary, and atomically reinstalls ~/.local/bin/vking + icon/desktop entry.

set -euo pipefail

readonly APP_NAME="VKing"
readonly BIN_NAME="vking"
# Desktop entry id must equal the GTK application id so Wayland compositors find the icon.
readonly APP_ID="dev.zaziki.vking"
readonly DEFAULT_REMOTE_URL="https://github.com/zazikii/VKing.git"
readonly DEFAULT_BRANCH="main"

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
INSTALL_DIR="${HOME}/.local/bin"
CONFIG_DIR="${XDG_CONFIG_HOME:-${HOME}/.config}/vking"
REMOTE_URL="${DEFAULT_REMOTE_URL}"
REMOTE_BRANCH="${DEFAULT_BRANCH}"
RUN_SYSTEM=0
RUN_CHECKS=0
FORCE_REBUILD=0
NO_COLOR_FLAG="${NO_COLOR:-0}"

if [[ ! -t 1 ]]; then
    NO_COLOR_FLAG=1
fi

usage() {
    cat <<EOF
${APP_NAME} updater

USAGE:
  ./update.sh [OPTIONS]

OPTIONS:
  --system          Also re-run system setup (packages, libvirt, firewall, btrfs) via setup.sh
  --check           Run cargo fmt, clippy (-D warnings), and tests before installing
  --force           Rebuild and reinstall even if git is already up to date
  --no-color        Disable ANSI color codes in output
  --remote <URL>    Git remote URL or name to pull from (default: ${DEFAULT_REMOTE_URL})
  --branch <NAME>   Branch to pull (default: ${DEFAULT_BRANCH})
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
        --no-color)
            NO_COLOR_FLAG=1
            shift
            ;;
        --remote)
            [[ $# -ge 2 ]] || { echo "error: --remote requires a URL or remote name" >&2; exit 2; }
            REMOTE_URL="$2"
            shift 2
            ;;
        --branch)
            [[ $# -ge 2 ]] || { echo "error: --branch requires a branch name" >&2; exit 2; }
            REMOTE_BRANCH="$2"
            shift 2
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

if [[ "${NO_COLOR_FLAG}" == "1" || "${NO_COLOR_FLAG}" == "true" ]]; then
    log()  { printf '[%s] %s\n' "${APP_NAME}" "$*"; }
    warn() { printf '[%s WARN] %s\n' "${APP_NAME}" "$*" >&2; }
    err()  { printf '[%s ERROR] %s\n' "${APP_NAME}" "$*" >&2; }
else
    log()  { printf '\033[1;34m[%s]\033[0m %s\n' "${APP_NAME}" "$*"; }
    warn() { printf '\033[1;33m[%s WARN]\033[0m %s\n' "${APP_NAME}" "$*" >&2; }
    err()  { printf '\033[1;31m[%s ERROR]\033[0m %s\n' "${APP_NAME}" "$*" >&2; }
fi

read_cargo_version() {
    awk '
        /^\[workspace\.package\]/ { in_pkg=1; next }
        /^\[/ { in_pkg=0 }
        in_pkg && /^version[[:space:]]*=/ {
            gsub(/.*=[[:space:]]*"/, "")
            gsub(/".*/, "")
            print
            exit
        }
    ' "${SCRIPT_DIR}/Cargo.toml" 2>/dev/null || echo "unknown"
}

if [[ "${EUID}" -eq 0 ]]; then
    err "Do not run this script as root. Run it as your regular user."
    exit 1
fi

# Ensure rustup/cargo is on PATH even when launched from a desktop/GUI session.
export PATH="${HOME}/.cargo/bin:${PATH}"

cd "${SCRIPT_DIR}"

# Remember repo path for VKing's in-app Settings updater.
mkdir -p "${CONFIG_DIR}"
printf '%s\n' "${SCRIPT_DIR}" > "${CONFIG_DIR}/repo-path"

OLD_REV="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
OLD_FULL="$(git rev-parse HEAD 2>/dev/null || true)"
OLD_VER="$(read_cargo_version)"

log "Pulling latest ${APP_NAME} from ${REMOTE_URL} (${REMOTE_BRANCH}) [currently v${OLD_VER}, ${OLD_REV}]..."
git pull --ff-only -- "${REMOTE_URL}" "${REMOTE_BRANCH}"

NEW_REV="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
NEW_FULL="$(git rev-parse HEAD 2>/dev/null || true)"
NEW_VER="$(read_cargo_version)"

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

# Check whether installed binary already matches this version when git didn't advance.
INSTALLED_VER=""
if [[ -x "${INSTALL_DIR}/${BIN_NAME}" ]]; then
    INSTALLED_VER="$("${INSTALL_DIR}/${BIN_NAME}" --version 2>/dev/null | awk '{print $2}' || true)"
fi

if [[ "${OLD_FULL}" == "${NEW_FULL}" && "${FORCE_REBUILD}" -eq 0 && -x "${INSTALL_DIR}/${BIN_NAME}" && "${INSTALLED_VER}" == "${NEW_VER}" ]]; then
    log "Already up to date at v${NEW_VER} (${NEW_REV}). Pass --force to rebuild anyway."
    exit 0
fi

if [[ "${OLD_REV}" != "${NEW_REV}" ]]; then
    log "Updated v${OLD_VER} (${OLD_REV}) -> v${NEW_VER} (${NEW_REV}):"
    git --no-pager log --oneline "${OLD_FULL}..${NEW_FULL}" || true
fi

if [[ "${RUN_CHECKS}" -eq 1 ]]; then
    log "Running fmt, clippy, and tests..."
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace
fi

log "Building ${APP_NAME} v${NEW_VER} (release)..."
cargo build --release --bin "${BIN_NAME}"

# Atomic binary swap (prevents ETXTBSY when updating while VKing is open).
mkdir -p "${INSTALL_DIR}"
TMP_BIN="${INSTALL_DIR}/.${BIN_NAME}.tmp.$$"
cp "${SCRIPT_DIR}/target/release/${BIN_NAME}" "${TMP_BIN}"
chmod 755 "${TMP_BIN}"
mv -f "${TMP_BIN}" "${INSTALL_DIR}/${BIN_NAME}"

# Refresh icon and desktop entry if present.
ICON_SRC="${SCRIPT_DIR}/crates/app/assets/vking-logo.png"
ICON_DIR="${HOME}/.local/share/icons/hicolor/512x512/apps"
APP_DIR="${HOME}/.local/share/applications"
mkdir -p "${ICON_DIR}" "${APP_DIR}"
if [[ -f "${ICON_SRC}" ]]; then
    install -Dm644 "${ICON_SRC}" "${ICON_DIR}/${BIN_NAME}.png"
fi
rm -f "${APP_DIR}/${BIN_NAME}.desktop"  # older installs used this name; it did not match the app id
cat > "${APP_DIR}/${APP_ID}.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=${APP_NAME}
Comment=Fast native KVM/QEMU virtual machine manager
Exec=${INSTALL_DIR}/${BIN_NAME}
Icon=${BIN_NAME}
StartupWMClass=${APP_ID}
Terminal=false
Categories=System;Emulator;
StartupNotify=true
EOF

log "Installed ${APP_NAME} v${NEW_VER} (${NEW_REV}) -> ${INSTALL_DIR}/${BIN_NAME}"

if [[ "${SETUP_CHANGED}" -eq 1 ]]; then
    warn "setup.sh changed in this update. Run './update.sh --system' if you want to apply new host/firewall/libvirt setup steps."
fi

if pgrep -x "${BIN_NAME}" >/dev/null 2>&1; then
    warn "${BIN_NAME} is currently running — restart it to use v${NEW_VER}."
fi
