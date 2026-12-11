<div align="center">

<img src="crates/app/assets/vking-logo.png" width="128" height="128" alt="VKing Logo"/>

# VKing

**A fast, native KVM/QEMU virtual machine manager for Linux.**

Built with Rust, GTK 4, libvirt, and zero-copy QEMU D-Bus DMABUF graphics — zero Electron, zero webviews, zero `virsh` shelling out.

<p>
  <a href="https://github.com/zazikii/VKing/actions/workflows/ci.yml">
    <img src="https://github.com/zazikii/VKing/actions/workflows/ci.yml/badge.svg" alt="CI"/>
  </a>
  <a href="https://www.rust-lang.org/">
    <img src="https://img.shields.io/badge/Rust-1.92%2B%20%7C%20Edition%202024-0f172a?logo=rust&logoColor=white" alt="Rust 1.92+"/>
  </a>
  <a href="https://gtk.org/">
    <img src="https://img.shields.io/badge/UI-GTK%204.14%2B-0f172a?logo=gnome&logoColor=white" alt="GTK 4.14+"/>
  </a>
  <a href="https://libvirt.org/">
    <img src="https://img.shields.io/badge/Hypervisor-KVM%20%2F%20QEMU%20%2F%20libvirt-0f172a" alt="KVM / QEMU / libvirt"/>
  </a>
  <a href="LICENSE">
    <img src="https://img.shields.io/badge/License-MIT-38bdf8" alt="MIT License"/>
  </a>
  <img src="https://img.shields.io/badge/Built%20with-AI-8b5cf6" alt="Built with AI"/>
</p>

[Install](#quick-start-any-linux-distro) ·
[Features](#features) ·
[GPU Support](#automatic-gpu--display-support) ·
[Architecture](#architecture) ·
[Shortcuts](#keyboard-shortcuts) ·
[Benchmarks](#performance--benchmarks) ·
[Contributing](CONTRIBUTING.md)

</div>

> **AI Disclosure:** VKing is designed and built with AI assistance. All code is compiled, linted (`clippy -D warnings`), tested against libvirt's `test:///default` driver, and verified on real Linux hardware, but please review scripts and configurations before using them in sensitive environments.

---

## Why VKing?

- **Instant & lightweight** — Native Rust binary (**4.3 MB** stripped), no garbage collector, no Electron/Tauri/webview overhead, sub-300 ms startup, and ~0% idle CPU when hidden.
- **Zero-copy local VM display** — Connects directly to QEMU's peer-to-peer D-Bus display via `virDomainOpenGraphicsFD`, importing GPU frames into `GdkDmabufTexture` + `GtkGraphicsOffload` with zero per-frame CPU copies (and explicit, never-silent fallbacks to D-Bus shared memory and VNC).
- **Zero-friction setup & boot** — Automatically provisions missing libvirt storage pools, starts inactive NAT networks, grants user-owned ISO read ACLs without `sudo`, picks the right GPU render node on AMD/Intel/hybrid/NVIDIA systems, and configures UFW/firewalld `virbr0` rules in `setup.sh`.
- **100% `virt-manager` compatible** — Existing VMs appear immediately, and editing a VM surgically patches only the changed XML byte spans so comments, `<metadata>`, PCI addresses, namespaces, and `<qemu:override>` blocks survive untouched.
- **Zaziki UI** — Dark, minimal, keyboard-first GTK 4 interface with all colors, fonts, spacing, and reduced-motion rules isolated in a single swappable CSS file.

---

## Quick Start (Any Linux Distro)

### One-command setup & install

Works automatically on **Arch / CachyOS / Manjaro / EndeavourOS** (`pacman`), **Debian / Ubuntu / Linux Mint / Pop!_OS** (`apt`), **Fedora / RHEL / Nobara** (`dnf`), **openSUSE** (`zypper`), and **Void Linux** (`xbps`), plus any other distro with GTK 4.14+, libvirt, and QEMU installed:

```bash
git clone https://github.com/zazikii/VKing.git
cd VKing
./setup.sh
```

`setup.sh` never runs as root (calling `sudo` only where needed). It detects your package manager and init system (`systemd`, `OpenRC`, `runit`), installs native dependencies and Rust ≥ 1.92, enables libvirt, configures user groups (`libvirt`, `kvm`), enables IPv4 forwarding, activates the `default` NAT network and `default` storage pool, opens `virbr0` bridge/DHCP/DNS/NAT in **UFW** or **firewalld** if active (and resyncs libvirt rules), checks btrfs copy-on-write on `/var/lib/libvirt/images` (explaining the speed vs. checksums trade-off and letting you choose), and installs `~/.local/bin/vking` plus icon & desktop launcher.

### Updating VKing

```bash
./update.sh           # fast git pull + release rebuild + reinstall
./update.sh --system  # also re-run host/firewall/libvirt setup checks
./update.sh --check   # run fmt, clippy (-D warnings), and tests before install
```

<details>
<summary><strong>Manual build & install steps (Arch / Debian / Fedora / openSUSE)</strong></summary>

```bash
# 1. Install native packages for your distro:

# Arch / CachyOS / EndeavourOS / Manjaro:
sudo pacman -S --needed base-devel pkgconf rustup gtk4 libvirt qemu-desktop \
  edk2-ovmf swtpm virtiofsd dnsmasq iptables-nft usbredir alsa-lib acl dmidecode ttf-jetbrains-mono

# Debian / Ubuntu (24.04+) / Linux Mint / Pop!_OS:
sudo apt update && sudo apt install -y build-essential pkg-config curl \
  libgtk-4-dev libvirt-dev libvirt-daemon-system libvirt-clients qemu-system-x86 qemu-utils \
  ovmf swtpm swtpm-tools virtiofsd dnsmasq-base libusbredirhost-dev libusb-1.0-0-dev libasound2-dev acl dmidecode fonts-jetbrains-mono

# Fedora / RHEL / Nobara:
sudo dnf install -y gcc gcc-c++ make pkgconf-pkg-config gtk4-devel libvirt libvirt-devel \
  libvirt-daemon-kvm qemu-kvm qemu-ui-dbus qemu-device-display-virtio-gpu-gl qemu-audio-dbus \
  edk2-ovmf swtpm swtpm-tools virtiofsd dnsmasq usbredir-devel alsa-lib-devel acl dmidecode jetbrains-mono-fonts

# openSUSE Tumbleweed / Leap:
sudo zypper install -y gcc gcc-c++ make pkg-config gtk4-devel libvirt libvirt-devel \
  libvirt-daemon-qemu qemu-x86 qemu-ovmf-x86_64 swtpm virtiofsd dnsmasq usbredir-devel \
  alsa-devel acl dmidecode jetbrains-mono-fonts

# 2. Ensure Rust stable (>= 1.92)
rustup default stable
rustup component add rustfmt clippy

# 3. Enable libvirt, group membership, default NAT network, and default storage pool
sudo systemctl enable --now libvirtd.service
sudo usermod -aG libvirt,kvm "$USER"
sudo virsh net-start default || true
sudo virsh net-autostart default || true
sudo virsh pool-define-as default dir --target /var/lib/libvirt/images || true
sudo virsh pool-build default || true
sudo virsh pool-start default || true
sudo virsh pool-autostart default || true

# If UFW is active, allow VM bridge/DHCP/DNS/NAT on virbr0 and resync libvirt:
sudo ufw allow in on virbr0 && sudo ufw allow out on virbr0
sudo ufw route allow in on virbr0 && sudo ufw route allow out on virbr0
echo 'net.ipv4.ip_forward = 1' | sudo tee /etc/sysctl.d/99-vking-libvirt.conf
sudo sysctl -w net.ipv4.ip_forward=1
sudo ufw reload && sudo systemctl restart libvirtd

# Log out and back in (or run `newgrp libvirt` in the current shell)

# 4. Verify, build, and launch VKing
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --bin vking
./target/release/vking
```

</details>

---

## Automatic GPU & Display Support

VKing inspects `/sys/class/drm/renderD*/device/{vendor,driver,boot_vga}` alongside libvirt domain capabilities and picks the best working graphics path automatically — **never falling back silently**:

| Host GPU Configuration | Driver | Automatic Default for Linux VMs |
|---|---|---|
| **AMD** (e.g. RX 9070 XT, Radeon iGPU) | `amdgpu` / `radeon` | **D-Bus P2P + 3D VirGL + zero-copy DMABUF** (prefers primary `boot_vga=1` GPU) |
| **Intel** (Arc or integrated graphics) | `xe` / `i915` | **D-Bus P2P + 3D VirGL + zero-copy DMABUF** |
| **Hybrid / Dual-GPU** (e.g. NVIDIA + AMD/Intel iGPU) | `nvidia` + Mesa | Automatically binds QEMU to the **AMD/Intel Mesa** render node for **3D VirGL + DMABUF** |
| **NVIDIA Proprietary Only** (e.g. RTX 3080) | `nvidia` | **D-Bus P2P 2D shared-memory (`ScanoutMap`)** — explicitly explained in UI & Setup Check (proprietary `nvidia` fails QEMU's GBM/EGL render-node init with `EGL_NOT_INITIALIZED`) |
| **NVIDIA Open-Source** | `nouveau` | **D-Bus P2P + 3D VirGL + DMABUF** |
| **Legacy / Remote-style VMs** | Any | Native **RFC 6143 VNC** fallback with QEMU Extended Key Event (`-258`) |

> Existing VMs that fail EGL render-node startup get a **one-click recovery button** directly on the error banner (either switching to an available Mesa render node or cleanly transitioning to 2D D-Bus SHM, including libvirt 12 `virtio-vga-gl` and Venus `<qemu:override>` cleanup).

---

## Features

| Area | What's Included |
|---|---|
| **VM List & Live Metrics** | Icon + word + muted-color state badge, live CPU %, RAM, disk I/O, and network I/O via one 1 Hz bulk `virConnectGetAllDomainStats` call (paused automatically when hidden). Discovers existing `virt-manager` VMs. |
| **Power Controls** | Start / Restore Saved, Shut Down (ACPI), Reboot, Pause / Resume, Save State (managed save), Force Off *(confirmed)*, Delete VM *(confirmed, lists exact disk files, keeps disks by default)*. |
| **VM Screen** | Embedded or chrome-free fullscreen (`F11`), collapsible sidebar (`Ctrl+B`), debounced guest auto-resize, bidirectional clipboard sharing, off-thread `cpal` audio playback with mute toggle, clear `Right Ctrl` capture release, full German ISO / AltGr QNUM scancodes (`ä, ö, ü, ß, @, €, < > |`), and live transport/resolution/FPS HUD. |
| **4-Step Create VM Wizard** | Pick ISO → Linux or Windows 11 → Resources & btrfs CoW check → Review & Start. Linux defaults: Q35, UEFI, `host-passthrough`, VirtIO disk with dedicated I/O thread (`cache=none`, `io=io_uring`, `discard=unmap`), multi-queue VirtIO NIC (`min(vcpus, 8)`), `memfd` shared memory, VirtIO-GPU 3D/blob, opt-in experimental **Vulkan Venus** (`<qemu:override>`). Windows 11 defaults: Hyper-V enlightenments, TPM 2.0 (`swtpm`), Secure Boot, `virtio-win` ISO prompt, 3D disabled with clear UI notice. |
| **Surgical Edit VM** | CPU & RAM, Display & 3D Acceleration / Render Node, Disks & Optical Media, Network Interfaces & Queues, USB Host Passthrough, `virtiofs` Shared Folders, Boot Order, and a `JetBrains Mono` Raw XML editor validated via `VIR_DOMAIN_DEFINE_VALIDATE`. |
| **Snapshots** | List, create, restore *(confirmed)*, and delete *(confirmed)*. |
| **First-Start Setup Check** | Checks `/dev/kvm`, libvirt daemon, user permissions, `default` network, UFW `virbr0` rules, OVMF UEFI firmware, GPU driver readiness, and btrfs CoW — with one-click copyable fix commands. |

---

## Architecture

VKing is a three-crate Cargo workspace with strict thread separation:

```mermaid
flowchart LR
    UI["vking (crates/app)<br/>GTK 4 · Zaziki UI<br/>Never blocks on libvirt"]
    DISP["vmui-display (crates/display)<br/>GdkDmabufTexture · GtkGraphicsOffload<br/>D-Bus P2P (DMABUF/SHM) · VNC · Audio"]
    CORE["vmui-core (crates/core)<br/>Zero GTK deps · Backend trait<br/>Surgical XML · Capability Probe"]
    WORKER["Libvirt Worker Thread<br/>Bulk 1 Hz stats (visibility-gated)<br/>Auto pools · networks · ISO ACLs"]
    EVENTS["Isolated poll(2) Event Loop<br/>virEventRegisterImpl<br/>Zero GMainContext races"]
    LIBVIRT[("libvirtd / QEMU<br/>qemu:///system")]

    UI <-->|"async-channel"| CORE
    UI --> DISP
    CORE --> WORKER
    CORE --> EVENTS
    WORKER <--> LIBVIRT
    EVENTS <-->|"Lifecycle push"| LIBVIRT
    DISP <-->|"virDomainOpenGraphicsFD<br/>SO_PEERCRED P2P D-Bus"| LIBVIRT
```

| Crate | Path | Responsibility |
|---|---|---|
| **`vmui-core`** | [`crates/core`](crates/core) | Hypervisor `Backend` trait (libvirt implemented today; ready for future backends like Proxmox), dedicated worker thread, isolated `poll(2)` libvirt event loop, 1 Hz bulk stats, span-based surgical XML patcher (`roxmltree`), GPU/host capability prober, VM builder, and Setup Check. **Zero GTK dependencies.** |
| **`vmui-display`** | [`crates/display`](crates/display) | Native GTK 4 VM display widget using `qemu-display` + `zbus` (zero-race atomic listener registration for `ScanoutDMABUF2`, `ScanoutDMABUF`, `ScanoutMap`, and `Scanout`), Linux `GdkDmabufTextureBuilder` + `GtkGraphicsOffload`, native RFB 3.8 VNC fallback, German ISO/AltGr QNUM keymap, clipboard sync, and off-thread `cpal` audio. |
| **`vking`** (`vmui-app`) | [`crates/app`](crates/app) | GTK 4.14+ Zaziki UI shell (no libadwaita, no webviews), VM list, power controls, 4-step wizard, surgical hardware + raw XML editor, snapshots manager, and Setup Check modal. |

### Zaziki UI Theme

All colors, fonts, spacing, radii, and reduced-motion rules live in a single swappable stylesheet: [`crates/app/assets/zaziki-theme.css`](crates/app/assets/zaziki-theme.css).
- Surfaces: near-black surfaces, near-white text, muted semantic colors for status only (always paired with an icon and word).
- Typography: `M PLUS Rounded 1c` for headings, `M PLUS 1p` for body text, `JetBrains Mono` for metrics and XML.
- Motion: fast micro-transitions (≤120 ms), expressive empty-state animation only, honoring the system reduced-motion setting.

---

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl + N` | Create new VM |
| `Ctrl + B` | Toggle VM list sidebar |
| `Ctrl + F` | Focus VM search filter |
| `Up` / `Down` | Navigate VM list |
| `Alt + 1` / `2` / `3` | Switch Screen / Edit / Snapshots tab |
| `F11` | Toggle chrome-free fullscreen VM screen |
| `Right Ctrl` | Release captured mouse & keyboard from VM |
| `?` | Open keyboard shortcuts reference |
| `Escape` | Close modal dialog |

---

## Performance & Benchmarks

Built with `cargo build --release --bin vking` (LTO thin, stripped binary: **4.3 MB**).

| Metric | Target | VKing (`test:///default`, macOS arm64) | VKing (CachyOS Wayland / Hyprland) | `virt-manager` (same CachyOS machine) |
|---|---|---|---|---|
| Start to usable VM list | `< 300 ms` | **199.6 ms** median (191.0 – 249.5 ms) | Run `./scripts/bench.sh` | Run `./scripts/bench.sh` |
| Memory (no VM screen open) | `< 150 MB` | **109.1 MB** median RSS (108.9 – 109.6 MB) | Run `./scripts/bench.sh` | Run `./scripts/bench.sh` |
| Idle CPU (window hidden) | `~ 0%` | Worker sleeps in blocking `recv()` | Run `./scripts/bench.sh` | Run `./scripts/bench.sh` |
| UI thread max callback | `< 8 ms` | **0 stalls > 8 ms** (runtime watchdog) | Verified live via watchdog | — |
| VM screen (DMABUF) | Monitor Hz, 0 CPU copy | Linux-only (`GdkDmabufTexture`) | Run on AMD RX 9070 XT / Mesa GPU | SPICE/VNC baseline |

<details>
<summary><strong>Running benchmarks & the standalone Step 0 DMABUF probe</strong></summary>

```bash
# Side-by-side startup & RSS benchmark
./scripts/bench.sh

# Standalone Step 0 DMABUF display probe (logs DMABUF vs SHM, FPS, and CPU %)
cd step0-probe
cargo run --release -- --iso /path/to/linux-live.iso
# Optional render node override:
cargo run --release -- --iso /path/to/linux-live.iso --rendernode /dev/dri/renderD128
```

</details>

---

## Safety & Testing

- **Never runs as root:** `vking` exits immediately if `geteuid() == 0`; libvirt access uses polkit or the `libvirt` group.
- **Explicit confirmations:** Required before Force Off, Delete VM, Snapshot Restore, and Snapshot Delete.
- **Disk preservation:** Deleting a VM always keeps disk images unless you explicitly tick the checkbox showing the exact file paths.
- **Safe automated test suite:** `cargo test --workspace` runs exclusively against libvirt's in-memory `test:///default` driver (never touching real KVM VMs); live probes only touch domains prefixed with `vking-test-` / `vmui-test-`.

---

## Roadmap

**Version 1 (implemented):** Core KVM/QEMU desktop management, zero-copy D-Bus DMABUF/SHM + VNC screen, Linux & Windows 11 wizard, surgical XML editing, snapshots, and host setup check.

**Planned for future versions (out of scope for v1):**
- PCIe / VFIO GPU passthrough wizard
- Remote libvirt hosts (`qemu+ssh://`)
- Additional `Backend` implementations (e.g., Proxmox VE)
- Live migration

---

## License & Acknowledgments

Released under the [MIT License](LICENSE).

Built on top of [`gtk4-rs`](https://gtk-rs.org/), [`virt`](https://crates.io/crates/virt), [`qemu-display`](https://crates.io/crates/qemu-display), [`zbus`](https://crates.io/crates/zbus), [`roxmltree`](https://crates.io/crates/roxmltree), and [`cpal`](https://crates.io/crates/cpal). QEMU P2P D-Bus integration research was informed by reading the upstream QEMU D-Bus display specification and libvirt documentation (no GPL-3.0 code was copied).
