#!/usr/bin/env bash
# Universal Linux setup & installer for VKing:
# - Auto-detects distro package manager (Arch/CachyOS, Debian/Ubuntu, Fedora/RHEL, openSUSE, Void, or generic)
# - Installs native GTK 4, libvirt, QEMU, OVMF, swtpm, virtiofsd, dnsmasq, usbredir & Rust >= 1.92
# - Configures libvirt, user groups, default NAT network, UFW/firewalld virbr0 rules,
#   IPv4 forwarding, default storage pool, and btrfs copy-on-write check
# - Builds, lints, tests, and installs VKing (~/.local/bin/vking + desktop icon & launcher)

set -euo pipefail

# Application display name and binary name kept in one place.
readonly APP_NAME="VKing"
readonly BIN_NAME="vking"
# Desktop entry id must equal the GTK application id so Wayland compositors find the icon.
readonly APP_ID="dev.zaziki.vking"
readonly MIN_RUST_MINOR=92

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
INSTALL_DIR="${HOME}/.local/bin"
SKIP_SYSTEM=0
NO_PROMPT=0
DISABLE_BTRFS_COW=0
GROUP_CHANGED=0

usage() {
    cat <<EOF
${APP_NAME} universal Linux setup & installer

USAGE:
  ./setup.sh [OPTIONS]

OPTIONS:
  --prefix <DIR>         Install binary into DIR (default: ~/.local/bin)
  --skip-system          Skip package, libvirt, firewall, group, and btrfs setup; only build & install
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
    err "This setup script targets Linux (detected: $(uname -s))."
    exit 1
fi

rust_meets_minimum() {
    command -v rustc >/dev/null 2>&1 || return 1
    local ver major minor
    ver="$(rustc --version | awk '{print $2}')"
    major="${ver%%.*}"
    minor="${ver#*.}"
    minor="${minor%%.*}"
    [[ "${major}" -gt 1 ]] || { [[ "${major}" -eq 1 ]] && [[ "${minor}" -ge "${MIN_RUST_MINOR}" ]]; }
}

install_packages() {
    if command -v pacman >/dev/null 2>&1; then
        log "Detected pacman (Arch / CachyOS / Manjaro / EndeavourOS) — installing dependencies..."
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
            alsa-lib
            acl
            dmidecode
            ttf-jetbrains-mono
        )
        if ! pacman -Qi iptables-nft >/dev/null 2>&1 && ! pacman -Qi nftables >/dev/null 2>&1; then
            if pacman -Qi iptables >/dev/null 2>&1; then
                warn "Legacy 'iptables' is installed; skipping 'iptables-nft' to avoid a pacman conflict."
            else
                pkgs+=(iptables-nft)
            fi
        fi
        if ! command -v cargo >/dev/null 2>&1 && ! command -v rustup >/dev/null 2>&1; then
            pkgs+=(rustup)
        fi
        sudo pacman -S --needed --noconfirm "${pkgs[@]}"

    elif command -v apt-get >/dev/null 2>&1; then
        log "Detected apt (Debian / Ubuntu / Linux Mint / Pop!_OS) — installing dependencies..."
        sudo apt-get update
        sudo apt-get install -y \
            build-essential \
            pkg-config \
            curl \
            libgtk-4-dev \
            libvirt-dev \
            libvirt-daemon-system \
            libvirt-clients \
            qemu-system-x86 \
            qemu-utils \
            ovmf \
            dnsmasq-base \
            libusbredirhost-dev \
            libusb-1.0-0-dev \
            libasound2-dev \
            acl \
            dmidecode \
            fonts-jetbrains-mono
        # Optional packages whose names vary across Debian/Ubuntu releases
        sudo apt-get install -y swtpm swtpm-tools >/dev/null 2>&1 || warn "Optional package 'swtpm' unavailable in apt (needed for Windows 11 TPM 2.0)."
        sudo apt-get install -y virtiofsd >/dev/null 2>&1 || warn "Optional package 'virtiofsd' unavailable in apt (needed for shared folders)."
        if ! command -v cargo >/dev/null 2>&1 && ! command -v rustup >/dev/null 2>&1; then
            sudo apt-get install -y rustup >/dev/null 2>&1 || true
        fi

    elif command -v dnf >/dev/null 2>&1; then
        log "Detected dnf (Fedora / RHEL / Nobara / Alma / Rocky) — installing dependencies..."
        sudo dnf install -y \
            gcc \
            gcc-c++ \
            make \
            pkgconf-pkg-config \
            curl \
            gtk4-devel \
            libvirt \
            libvirt-devel \
            libvirt-daemon-kvm \
            qemu-kvm \
            edk2-ovmf \
            swtpm \
            swtpm-tools \
            virtiofsd \
            dnsmasq \
            usbredir-devel \
            alsa-lib-devel \
            acl \
            dmidecode \
            jetbrains-mono-fonts
        # Fedora splits QEMU display plugins into subpackages
        sudo dnf install -y qemu-ui-dbus qemu-device-display-virtio-gpu-gl qemu-audio-dbus >/dev/null 2>&1 || true
        if ! command -v cargo >/dev/null 2>&1 && ! command -v rustup >/dev/null 2>&1; then
            sudo dnf install -y rustup >/dev/null 2>&1 || true
        fi

    elif command -v zypper >/dev/null 2>&1; then
        log "Detected zypper (openSUSE Tumbleweed / Leap) — installing dependencies..."
        sudo zypper --non-interactive install --no-recommends \
            gcc \
            gcc-c++ \
            make \
            pkg-config \
            curl \
            gtk4-devel \
            libvirt \
            libvirt-devel \
            libvirt-daemon-qemu \
            qemu-x86 \
            qemu-ovmf-x86_64 \
            swtpm \
            virtiofsd \
            dnsmasq \
            usbredir-devel \
            alsa-devel \
            acl \
            dmidecode \
            jetbrains-mono-fonts
        if ! command -v cargo >/dev/null 2>&1 && ! command -v rustup >/dev/null 2>&1; then
            sudo zypper --non-interactive install --no-recommends rustup >/dev/null 2>&1 || true
        fi

    elif command -v xbps-install >/dev/null 2>&1; then
        log "Detected xbps (Void Linux) — installing dependencies..."
        sudo xbps-install -Sy \
            base-devel \
            pkg-config \
            curl \
            gtk4-devel \
            libvirt \
            libvirt-devel \
            qemu \
            edk2-ovmf \
            swtpm \
            dnsmasq \
            usbredir-devel \
            alsa-lib-devel \
            acl \
            dmidecode \
            font-jetbrains-mono-ttf
        if ! command -v cargo >/dev/null 2>&1 && ! command -v rustup >/dev/null 2>&1; then
            sudo xbps-install -Sy rustup >/dev/null 2>&1 || true
        fi

    else
        warn "Unrecognized package manager (NixOS / Gentoo / Alpine / custom Linux)."
        warn "Ensure these native libraries & tools are available: gtk4 (>=4.14), libvirt, qemu, ovmf, dnsmasq, usbredir, alsa-lib, acl, pkg-config, rust >= 1.${MIN_RUST_MINOR}."
    fi
}

ensure_rust_toolchain() {
    export PATH="${HOME}/.cargo/bin:${PATH}"

    if command -v rustup >/dev/null 2>&1; then
        if ! rustup show active-toolchain >/dev/null 2>&1; then
            log "Initializing Rust stable toolchain via rustup..."
            rustup default stable
        elif ! rust_meets_minimum; then
            log "Updating Rust stable toolchain to >= 1.${MIN_RUST_MINOR}..."
            rustup update stable
        fi
        rustup component add rustfmt clippy >/dev/null 2>&1 || true
    elif ! rust_meets_minimum; then
        if command -v curl >/dev/null 2>&1 && command -v sha256sum >/dev/null 2>&1; then
            local arch triple tmp_dir base_url
            arch="$(uname -m)"
            case "${arch}" in
                x86_64)  triple="x86_64-unknown-linux-gnu" ;;
                aarch64) triple="aarch64-unknown-linux-gnu" ;;
                *)
                    err "Unsupported architecture '${arch}' for automatic rustup-init download; install rustup via your package manager."
                    exit 1
                    ;;
            esac
            base_url="https://static.rust-lang.org/rustup/dist/${triple}"
            tmp_dir="$(mktemp -d)"
            log "Downloading rustup-init (${triple}) and verifying SHA-256 checksum..."
            if ! curl --proto '=https' --tlsv1.2 -fsSL "${base_url}/rustup-init" -o "${tmp_dir}/rustup-init" \
                || ! curl --proto '=https' --tlsv1.2 -fsSL "${base_url}/rustup-init.sha256" -o "${tmp_dir}/rustup-init.sha256"; then
                rm -rf "${tmp_dir}"
                err "Failed to download rustup-init or its SHA-256 checksum."
                exit 1
            fi
            if ! (cd "${tmp_dir}" && sha256sum -c rustup-init.sha256); then
                rm -rf "${tmp_dir}"
                err "SHA-256 verification of rustup-init failed! Aborting."
                exit 1
            fi
            chmod 755 "${tmp_dir}/rustup-init"
            "${tmp_dir}/rustup-init" -y --default-toolchain stable --component rustfmt,clippy
            rm -rf "${tmp_dir}"
            export PATH="${HOME}/.cargo/bin:${PATH}"
        else
            err "Rust >= 1.${MIN_RUST_MINOR} is required. Install 'rustup' via your distro package manager."
            exit 1
        fi
    fi

    if ! command -v cargo >/dev/null 2>&1; then
        err "cargo was not found after toolchain setup."
        exit 1
    fi
}

enable_libvirt_service() {
    if command -v systemctl >/dev/null 2>&1; then
        if systemctl is-active --quiet virtqemud.socket 2>/dev/null || systemctl is-active --quiet virtqemud.service 2>/dev/null; then
            log "Modular libvirt daemon (virtqemud) is active."
            sudo systemctl enable --now virtqemud.socket virtnetworkd.socket virtstoraged.socket >/dev/null 2>&1 || true
        elif systemctl list-unit-files libvirtd.service >/dev/null 2>&1; then
            log "Enabling and starting libvirtd.service..."
            sudo systemctl enable --now libvirtd.service
        else
            log "Enabling and starting modular libvirt sockets..."
            sudo systemctl enable --now virtqemud.socket virtnetworkd.socket virtstoraged.socket >/dev/null 2>&1 || true
        fi
    elif command -v rc-service >/dev/null 2>&1; then
        log "Enabling and starting libvirtd (OpenRC)..."
        sudo rc-update add libvirtd default >/dev/null 2>&1 || true
        sudo rc-service libvirtd start || true
    elif command -v sv >/dev/null 2>&1 && [[ -d /etc/sv/libvirtd ]]; then
        log "Enabling libvirtd (runit)..."
        sudo ln -sf /etc/sv/libvirtd /var/service/libvirtd
        sudo sv up libvirtd || true
    else
        warn "Could not detect systemd/OpenRC/runit; ensure libvirtd is running."
    fi
}

reload_libvirt_networking() {
    if command -v systemctl >/dev/null 2>&1; then
        if systemctl is-active --quiet virtnetworkd.service 2>/dev/null; then
            sudo systemctl restart virtnetworkd.service >/dev/null 2>&1 || true
        elif systemctl is-active --quiet libvirtd.service 2>/dev/null; then
            sudo systemctl restart libvirtd.service >/dev/null 2>&1 || true
        fi
    elif command -v rc-service >/dev/null 2>&1; then
        sudo rc-service libvirtd restart >/dev/null 2>&1 || true
    fi
}

ensure_default_network_and_firewall() {
    # Define 'default' NAT network if missing on distros that don't ship it pre-defined.
    # Libvirt manages net.ipv4.ip_forward automatically when its NAT network starts, so we
    # intentionally do not install a permanent /etc/sysctl.d forwarding override.
    if command -v virsh >/dev/null 2>&1; then
        if ! sudo virsh net-info default >/dev/null 2>&1; then
            if [[ -f /usr/share/libvirt/networks/default.xml ]]; then
                log "Defining libvirt 'default' NAT network from /usr/share/libvirt/networks/default.xml..."
                sudo virsh net-define /usr/share/libvirt/networks/default.xml || true
            else
                log "Defining standard libvirt 'default' NAT network (192.168.122.0/24 on virbr0)..."
                sudo virsh net-define /dev/stdin <<'EOF' || true
<network>
  <name>default</name>
  <forward mode='nat'/>
  <bridge name='virbr0' stp='on' delay='0'/>
  <ip address='192.168.122.1' netmask='255.255.255.0'>
    <dhcp>
      <range start='192.168.122.2' end='192.168.122.254'/>
    </dhcp>
  </ip>
</network>
EOF
            fi
        fi

        if sudo virsh net-info default >/dev/null 2>&1; then
            if ! sudo virsh net-info default | grep -qE '^Active:\s+yes'; then
                log "Starting libvirt 'default' network..."
                sudo virsh net-start default || warn "Failed to start libvirt 'default' network; check firewall/dnsmasq."
            fi
            if ! sudo virsh net-info default | grep -qE '^Autostart:\s+yes'; then
                log "Enabling autostart on libvirt 'default' network..."
                sudo virsh net-autostart default || true
            fi
        fi
    fi

    # Configure active host firewalls so virbr0 DHCP (67/udp), DNS (53/udp+tcp), and NAT forwarding work
    # without exposing arbitrary host ports to VMs.
    if command -v ufw >/dev/null 2>&1 && sudo ufw status 2>/dev/null | grep -q "Status: active"; then
        log "Detected active UFW firewall — allowing VM DHCP/DNS & NAT forwarding on virbr0..."
        # Remove older broad virbr0 host-input rules if present from earlier setup runs.
        sudo ufw --force delete allow in on virbr0 >/dev/null 2>&1 || true
        sudo ufw --force delete allow out on virbr0 >/dev/null 2>&1 || true
        # Allow only DHCP (67/udp) and DNS (53/udp, 53/tcp) from VMs to the host on virbr0.
        sudo ufw allow in on virbr0 to any port 67 proto udp comment "${APP_NAME} libvirt DHCP" >/dev/null || true
        sudo ufw allow in on virbr0 to any port 53 proto udp comment "${APP_NAME} libvirt DNS" >/dev/null || true
        sudo ufw allow in on virbr0 to any port 53 proto tcp comment "${APP_NAME} libvirt DNS" >/dev/null || true
        # Allow NAT packet forwarding through virbr0.
        sudo ufw route allow in on virbr0 comment "${APP_NAME} libvirt NAT out" >/dev/null || true
        sudo ufw route allow out on virbr0 comment "${APP_NAME} libvirt NAT in" >/dev/null || true
        sudo ufw reload >/dev/null 2>&1 || true
        # Re-sync libvirt's NAT/MASQUERADE rules and ip_forward AFTER ufw reload.
        reload_libvirt_networking
    elif command -v firewall-cmd >/dev/null 2>&1 && systemctl is-active --quiet firewalld 2>/dev/null; then
        log "Detected active firewalld — binding virbr0 to libvirt zone..."
        sudo firewall-cmd --zone=libvirt --add-interface=virbr0 --permanent >/dev/null 2>&1 || true
        sudo firewall-cmd --reload >/dev/null 2>&1 || true
        reload_libvirt_networking
    fi
}

setup_system() {
    install_packages
    ensure_rust_toolchain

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

    enable_libvirt_service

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

    ensure_default_network_and_firewall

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
    if command -v virsh >/dev/null 2>&1; then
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

    rm -f "${app_dir}/${BIN_NAME}.desktop"  # older installs used this name; it did not match the app id
    cat > "${app_dir}/${APP_ID}.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=${APP_NAME}
Comment=Fast native KVM/QEMU virtual machine manager
Exec=${bin_path}
Icon=${BIN_NAME}
StartupWMClass=${APP_ID}
Terminal=false
Categories=System;Emulator;
StartupNotify=true
EOF
    log "Installed desktop entry: ${app_dir}/${APP_ID}.desktop"
}

build_and_install() {
    export PATH="${HOME}/.cargo/bin:${PATH}"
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
        local cfg_dir="${XDG_CONFIG_HOME:-${HOME}/.config}/vking"
        mkdir -p "${cfg_dir}"
        printf '%s\n' "${SCRIPT_DIR}" > "${cfg_dir}/repo-path"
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
