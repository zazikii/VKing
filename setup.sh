#!/usr/bin/env bash
# Setup script for CachyOS / Arch Linux:
# - Installs native packages & Rust toolchain
# - Configures libvirt, user groups, default NAT network, and checks KVM / GPU render nodes / btrfs CoW
# - Builds, lints, and installs the app (Step 0 probe today; full `vmui` app once the workspace exists)

set -euo pipefail

# Application display name and binary name kept in one place.
readonly APP_NAME="VKing"
readonly BIN_NAME="vking"

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
INSTALL_DIR="${HOME}/.local/bin"
SKIP_SYSTEM=0
NO_PROMPT=0
DISABLE_BTRFS_COW=0
GROUP_CHANGED=0

usage() {
    cat <<EOF
${APP_NAME} CachyOS / Arch Linux setup & installer

USAGE:
  ./setup.sh [OPTIONS]

OPTIONS:
  --prefix <DIR>         Install binary into DIR (default: ~/.local/bin)
  --skip-system          Skip pacman, libvirt, group, and btrfs setup; only build & install
  --disable-btrfs-cow    Disable btrfs copy-on-write on /var/lib/libvirt/images without prompting
  --no-prompt            Non-interactive mode (leaves btrfs CoW unchanged unless --disable-btrfs-cow is set)
  -h, --help             Show this help
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --prefix)
            [[ $# -ge 2 ]] || { echo "error: --prefix requires a directory" >&2; exit 2; }
            INSTALL_DIR="$2"
            shift 2
            ;;
        --skip-system)
            SKIP_SYSTEM=1
            shift
            ;;
        --disable-btrfs-cow)
            DISABLE_BTRFS_COW=1
            shift
            ;;
        --no-prompt)
            NO_PROMPT=1
            shift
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
    err "Do not run this script as root. Run it as your regular user; sudo will be invoked only where required."
    exit 1
fi

if [[ "$(uname -s)" != "Linux" ]]; then
    err "This setup script targets CachyOS / Arch Linux (detected: $(uname -s))."
    exit 1
fi

setup_system() {
    if ! command -v pacman >/dev/null 2>&1; then
        err "pacman not found. This script expects CachyOS or Arch Linux."
        exit 1
    fi

    log "Installing system packages via pacman..."
    local pkgs=(
        base-devel
        pkgconf
        gtk4
        libvirt
        qemu-desktop
        edk2-ovmf
        swtpm
        virtiofsd
        dnsmasq
        usbredir
        dmidecode
        ttf-jetbrains-mono
    )

    # Default NAT networking needs nftables or iptables-nft. Avoid conflicting with an existing backend.
    if ! pacman -Qi iptables-nft >/dev/null 2>&1 && ! pacman -Qi nftables >/dev/null 2>&1; then
        if pacman -Qi iptables >/dev/null 2>&1; then
            warn "Legacy 'iptables' is installed; skipping 'iptables-nft' to avoid a pacman conflict. Ensure libvirt default NAT works or switch to iptables-nft/nftables."
        else
            pkgs+=(iptables-nft)
        fi
    fi

    if ! command -v cargo >/dev/null 2>&1 && ! command -v rustup >/dev/null 2>&1; then
        pkgs+=(rustup)
    fi

    sudo pacman -S --needed --noconfirm "${pkgs[@]}"

    # Ensure Rust stable toolchain + rustfmt + clippy are available.
    if command -v rustup >/dev/null 2>&1; then
        if ! rustup show active-toolchain >/dev/null 2>&1; then
            log "Initializing Rust stable toolchain via rustup..."
            rustup default stable
        fi
        rustup component add rustfmt clippy >/dev/null 2>&1 || true
    elif ! command -v cargo >/dev/null 2>&1; then
        err "cargo was not found after package installation."
        exit 1
    fi

    # Check KVM availability.
    if [[ -e /dev/kvm ]]; then
        log "KVM device present: $(ls -l /dev/kvm)"
    else
        warn "/dev/kvm not found! Enable AMD-V / Intel VT-x in BIOS/UEFI and ensure the kvm kernel module is loaded."
    fi

    # List DRI render nodes and kernel drivers so AMD / Intel / NVIDIA paths are clear.
    log "Detected GPU render nodes:"
    local found_render=0
    local found_mesa=0
    local found_nvidia_prop=0
    for node in /dev/dri/renderD*; do
        [[ -e "${node}" ]] || continue
        found_render=1
        local name vendor_file vendor driver_link driver boot_vga label mode_note
        name="$(basename "${node}")"
        vendor_file="/sys/class/drm/${name}/device/vendor"
        vendor="unknown"
        [[ -r "${vendor_file}" ]] && vendor="$(<"${vendor_file}")"
        driver_link="$(readlink -f "/sys/class/drm/${name}/device/driver" 2>/dev/null || true)"
        driver="$(basename "${driver_link:-unknown}")"
        boot_vga="0"
        [[ -r "/sys/class/drm/${name}/device/boot_vga" ]] && boot_vga="$(<"/sys/class/drm/${name}/device/boot_vga")"
        case "${vendor}" in
            0x1002) label="AMD" ;;
            0x10de) label="NVIDIA" ;;
            0x8086) label="Intel" ;;
            *)      label="Vendor ${vendor}" ;;
        esac
        if [[ "${driver}" == "nvidia" ]]; then
            found_nvidia_prop=1
            mode_note="proprietary driver — QEMU VirGL/EGL unsupported; 2D D-Bus SHM fallback"
        else
            found_mesa=1
            mode_note="Mesa DRM — zero-copy DMABUF + 3D VirGL ready"
        fi
        local primary_tag=""
        [[ "${boot_vga}" == "1" ]] && primary_tag=", primary"
        printf '  - %s (%s, driver: %s%s) -> %s\n' "${node}" "${label}" "${driver}" "${primary_tag}" "${mode_note}"
    done
    if [[ "${found_render}" -eq 0 ]]; then
        warn "No /dev/dri/renderD* nodes found. GPU-accelerated DMABUF requires a working DRM driver."
    elif [[ "${found_mesa}" -eq 1 ]]; then
        log "${APP_NAME} will automatically select a Mesa GPU render node (AMD/Intel) for zero-copy DMABUF."
    elif [[ "${found_nvidia_prop}" -eq 1 ]]; then
        log "${APP_NAME} will automatically default new VMs on this host to D-Bus P2P 2D shared-memory display."
    fi

    # Enable and start libvirt (respecting modular virtqemud if already in use).
    if systemctl is-active --quiet virtqemud.socket 2>/dev/null || systemctl is-active --quiet virtqemud.service 2>/dev/null; then
        log "Modular libvirt daemon (virtqemud) is already active."
        sudo systemctl enable --now virtqemud.socket virtnetworkd.socket virtstoraged.socket >/dev/null 2>&1 || true
    else
        log "Enabling and starting libvirtd.service..."
        sudo systemctl enable --now libvirtd.service
    fi

    # Add current user to libvirt (and kvm if present) so the app never runs as root.
    local groups_to_add=()
    if getent group libvirt >/dev/null 2>&1 && ! id -nG "${USER}" | grep -qw libvirt; then
        groups_to_add+=(libvirt)
    fi
    if getent group kvm >/dev/null 2>&1 && ! id -nG "${USER}" | grep -qw kvm; then
        groups_to_add+=(kvm)
    fi
    if [[ ${#groups_to_add[@]} -gt 0 ]]; then
        local csv
        csv="$(IFS=,; echo "${groups_to_add[*]}")"
        log "Adding user '${USER}' to group(s): ${csv}"
        sudo usermod -aG "${csv}" "${USER}"
        GROUP_CHANGED=1
    else
        log "User '${USER}' already has required virtualization group membership."
    fi

    # Ensure libvirt default NAT network exists, is active, and autostarts.
    if sudo virsh net-info default >/dev/null 2>&1; then
        if ! sudo virsh net-info default | grep -qE '^Active:\s+yes'; then
            log "Starting libvirt 'default' network..."
            sudo virsh net-start default || warn "Failed to start libvirt 'default' network; check firewall/dnsmasq."
        fi
        if ! sudo virsh net-info default | grep -qE '^Autostart:\s+yes'; then
            log "Enabling autostart on libvirt 'default' network..."
            sudo virsh net-autostart default || true
        fi
    else
        warn "Libvirt 'default' network is not defined. Check /usr/share/libvirt/networks/default.xml."
    fi

    # Allow VM DHCP, DNS, and NAT forwarding on virbr0 when UFW (default on CachyOS) or firewalld is active.
    if command -v ufw >/dev/null 2>&1 && sudo ufw status 2>/dev/null | grep -q "Status: active"; then
        log "Detected active UFW firewall — allowing VM DHCP/DNS/NAT on virbr0..."
        sudo ufw allow in on virbr0 to any port 67 proto udp comment "${APP_NAME} libvirt DHCP" >/dev/null || true
        sudo ufw allow in on virbr0 to any port 53 comment "${APP_NAME} libvirt DNS" >/dev/null || true
        sudo ufw route allow in on virbr0 comment "${APP_NAME} libvirt NAT out" >/dev/null || true
        sudo ufw route allow out on virbr0 comment "${APP_NAME} libvirt NAT in" >/dev/null || true
        sudo ufw reload >/dev/null 2>&1 || true
    elif command -v firewall-cmd >/dev/null 2>&1 && systemctl is-active --quiet firewalld 2>/dev/null; then
        log "Detected active firewalld — binding virbr0 to libvirt zone..."
        sudo firewall-cmd --zone=libvirt --add-interface=virbr0 --permanent >/dev/null 2>&1 || true
        sudo firewall-cmd --reload >/dev/null 2>&1 || true
    fi

    # Check btrfs Copy-on-Write on /var/lib/libvirt/images and let the user decide.
    local images_dir="/var/lib/libvirt/images"
    sudo mkdir -p "${images_dir}"
    local fstype
    fstype="$(stat -f -c %T "${images_dir}" 2>/dev/null || echo unknown)"
    if [[ "${fstype}" == "btrfs" ]]; then
        local attrs
        attrs="$(lsattr -d "${images_dir}" 2>/dev/null | awk '{print $1}' || true)"
        if [[ "${attrs}" != *C* ]]; then
            local apply_nocow=0
            if [[ "${DISABLE_BTRFS_COW}" -eq 1 ]]; then
                apply_nocow=1
            elif [[ "${NO_PROMPT}" -eq 0 ]]; then
                echo
                warn "${images_dir} is on btrfs with copy-on-write (CoW) enabled."
                echo "  Trade-off: Disabling CoW (chattr +C) prevents heavy fragmentation and makes VM"
                echo "  disks significantly faster, but btrfs will not verify data checksums for new"
                echo "  VM images created in that folder."
                read -r -p "Disable btrfs CoW on ${images_dir} now? [y/N] " reply
                if [[ "${reply}" =~ ^[Yy]$ ]]; then
                    apply_nocow=1
                fi
            else
                warn "${images_dir} is on btrfs with CoW enabled (pass --disable-btrfs-cow to disable)."
            fi

            if [[ "${apply_nocow}" -eq 1 ]]; then
                log "Disabling btrfs CoW on ${images_dir} (chattr +C)..."
                sudo chattr +C "${images_dir}"
            fi
        else
            log "btrfs CoW is already disabled (No_COW) on ${images_dir}."
        fi
    fi

    # Ensure libvirt 'default' storage pool exists, is active, and autostarts.
    if ! sudo virsh pool-info default >/dev/null 2>&1; then
        log "Defining libvirt 'default' storage pool at ${images_dir}..."
        sudo virsh pool-define-as default dir --target "${images_dir}" || warn "Failed to define libvirt 'default' storage pool."
    fi
    if sudo virsh pool-info default >/dev/null 2>&1; then
        if ! sudo virsh pool-info default | grep -qE '^State:\s+running'; then
            log "Starting libvirt 'default' storage pool..."
            sudo virsh pool-build default >/dev/null 2>&1 || true
            sudo virsh pool-start default || warn "Failed to start libvirt 'default' storage pool."
        fi
        if ! sudo virsh pool-info default | grep -qE '^Autostart:\s+yes'; then
            log "Enabling autostart on libvirt 'default' storage pool..."
            sudo virsh pool-autostart default || true
        fi
    fi
}

install_desktop_entry() {
    local bin_path="$1"
    local app_dir="${HOME}/.local/share/applications"
    local icon_dir="${HOME}/.local/share/icons/hicolor/512x512/apps"
    mkdir -p "${app_dir}" "${icon_dir}"

    local icon_src="${SCRIPT_DIR}/crates/app/assets/vking-logo.png"
    if [[ -f "${icon_src}" ]]; then
        install -Dm644 "${icon_src}" "${icon_dir}/${BIN_NAME}.png"
        log "Installed icon: ${icon_dir}/${BIN_NAME}.png"
    fi

    cat > "${app_dir}/${BIN_NAME}.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=${APP_NAME}
Comment=Fast native KVM/QEMU virtual machine manager
Exec=${bin_path}
Icon=${BIN_NAME}
Terminal=false
Categories=System;Emulator;
StartupNotify=true
EOF
    log "Installed desktop entry: ${app_dir}/${BIN_NAME}.desktop"
}

build_and_install() {
    mkdir -p "${INSTALL_DIR}"

    if [[ -f "${SCRIPT_DIR}/Cargo.toml" ]]; then
        log "Building full ${APP_NAME} workspace (release)..."
        (
            cd "${SCRIPT_DIR}"
            cargo fmt --all -- --check
            cargo clippy --workspace --all-targets -- -D warnings
            cargo test --workspace
            cargo build --release --bin "${BIN_NAME}"
        )

        local src_bin="${SCRIPT_DIR}/target/release/${BIN_NAME}"
        if [[ ! -x "${src_bin}" ]]; then
            err "Expected built binary at ${src_bin}, but it was not found."
            exit 1
        fi

        install -Dm755 "${src_bin}" "${INSTALL_DIR}/${BIN_NAME}"
        install_desktop_entry "${INSTALL_DIR}/${BIN_NAME}"
        INSTALLED_BIN="${INSTALL_DIR}/${BIN_NAME}"
        INSTALLED_MODE="app"
    elif [[ -f "${SCRIPT_DIR}/step0-probe/Cargo.toml" ]]; then
        log "Full workspace not created yet — building Step 0 display probe (${BIN_NAME}-step0-probe)..."
        (
            cd "${SCRIPT_DIR}/step0-probe"
            cargo fmt --all -- --check
            cargo clippy -- -D warnings
            cargo build --release
        )

        local src_bin="${SCRIPT_DIR}/step0-probe/target/release/vmui-step0-probe"
        install -Dm755 "${src_bin}" "${INSTALL_DIR}/${BIN_NAME}-step0-probe"
        INSTALLED_BIN="${INSTALL_DIR}/${BIN_NAME}-step0-probe"
        INSTALLED_MODE="step0"
    else
        err "Neither Cargo.toml nor step0-probe/Cargo.toml found in ${SCRIPT_DIR}."
        exit 1
    fi

    log "Installed binary: ${INSTALLED_BIN}"
}

if [[ "${SKIP_SYSTEM}" -eq 0 ]]; then
    setup_system
else
    log "Skipping system setup (--skip-system)."
fi

build_and_install

echo
log "Setup complete!"
if [[ ":${PATH}:" != *":${INSTALL_DIR}:"* ]]; then
    warn "${INSTALL_DIR} is not in your PATH. Add this to your shell config (~/.zshrc or ~/.bashrc):"
    echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
fi

if [[ "${GROUP_CHANGED}" -eq 1 ]]; then
    warn "Group membership changed. Log out and back in, or run 'newgrp libvirt' in this shell before running."
fi

if [[ "${INSTALLED_MODE}" == "step0" ]]; then
    echo
    echo "Run the Step 0 display probe (pass a Linux live ISO to exercise full 3D VirGL + blob DMABUF):"
    echo "  ${INSTALLED_BIN} --iso /path/to/linux-live.iso"
    echo "Optional: pin a GPU render node with --rendernode /dev/dri/renderD128"
else
    echo
    echo "Launch ${APP_NAME}:"
    echo "  ${INSTALLED_BIN}"
fi
