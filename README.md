<div align="center">

<img src="crates/app/assets/vking-logo.png" width="112" height="112" alt="VKing">

<h1>VKing</h1>

<p><strong>Native speed. Local frames. Zero overhead.</strong></p>

<p>Fast, native KVM/QEMU virtual machine manager for Linux built with Rust, GTK 4, libvirt and zero-copy QEMU D-Bus DMABUF display.</p>

<p>
  <a href="https://github.com/zazikii/VKing/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/zazikii/VKing/actions/workflows/ci.yml/badge.svg"></a>
  <img alt="Rust 1.92+" src="https://img.shields.io/badge/Rust-%3E%3D1.92-DE3F24?logo=rust&logoColor=white">
  <img alt="GTK 4.14+" src="https://img.shields.io/badge/GTK-%3E%3D4.14-4A86CF?logo=gnome&logoColor=white">
  <img alt="Linux Wayland and X11" src="https://img.shields.io/badge/platform-Linux%20(Wayland%20%2B%20X11)-38BDF8">
  <img alt="D-Bus DMABUF" src="https://img.shields.io/badge/display-D--Bus%20DMABUF-0F766E">
  <img alt="KVM and libvirt" src="https://img.shields.io/badge/hypervisor-KVM%20%2F%20libvirt-7C3AED">
  <img alt="Vibecoded" src="https://img.shields.io/badge/vibecoded-yes-FF6B6B">
  <img alt="Public source" src="https://img.shields.io/badge/source-public-2EA043">
  <img alt="License MIT" src="https://img.shields.io/badge/license-MIT-0F766E">
</p>

</div>

> [!WARNING]
> **Vibecoded.** VKing was built with heavy AI assistance. It has an automated `test:///default` test suite, strict Clippy linting (`-D warnings`) and real-hardware testing, but it is young software. Review the code, run the tests, keep independent backups of important VM disks, and do not rely on it as the sole safeguard for critical virtual machines.

> [!NOTE]
> **Open source and public repository, free to use.** VKing is released under the MIT license. The complete source is available to clone, fork, modify, audit and redistribute. Read the [license](#license).

VKing is a lightweight desktop front end for KVM/QEMU through libvirt (`qemu:///system`). There is no Electron, no Tauri, no webview, no libadwaita, and no runtime shelling out to `virsh` or `virt-install`. Existing `virt-manager` VMs show up automatically and keep working in `virt-manager` after being edited in VKing.

> [!IMPORTANT]
> VKing **never runs as root** (`geteuid() == 0` exits immediately) and **never falls back silently** from DMABUF. Access to libvirt uses the `libvirt` group or polkit — note that **membership in the `libvirt` group is root-equivalent** on the host, which is what `setup.sh` grants when adding your user to `libvirt`. Any GPU driver limitation or DMABUF import error is surfaced explicitly in the UI.

## Contents

- [Why VKing](#why-vking)
- [What VKing manages](#what-vking-manages)
- [Architecture](#architecture)
- [Quick start](#quick-start)
- [GPU and display model](#gpu-and-display-model)
- [VM defaults and compatibility](#vm-defaults-and-compatibility)
- [Keyboard shortcuts and CLI](#keyboard-shortcuts-and-cli)
- [Benchmarks](#benchmarks)
- [Safety and security](#safety-and-security)
- [Documentation](#documentation)
- [Development](#development)
- [Contributing](#contributing)
- [License](#license)

## Why VKing

| | |
| --- | --- |
| **Native Rust + GTK 4** | Compiled native binary (**4.3 MB** stripped), no garbage collector, no browser engine and under 150 MB RAM idle. |
| **Zero-copy VM frames** | Connects to QEMU's peer-to-peer D-Bus display via `virDomainOpenGraphicsFD` and hands DMABUF textures straight to Wayland via `GdkDmabufTexture` + `GtkGraphicsOffload`. |
| **Never blocks the UI** | All libvirt FFI calls run on a dedicated worker thread over channels; an isolated `poll(2)` event loop pushes VM state changes immediately without polling. |
| **Zero-polling hidden idle** | Live metrics use a single 1 Hz bulk `virConnectGetAllDomainStats` call only while visible; hidden windows sleep at ~0% CPU. |
| **Surgical XML editing** | Edits splice only the affected byte spans in existing domain XML, leaving `virt-manager` metadata, comments, namespaces, PCI addresses and `<qemu:override>` blocks byte-for-byte intact. |
| **Low-friction boot** | Automatically provisions missing libvirt storage pools, starts inactive virtual networks, and reconciles GPU/3D XML cleanly — without silently altering host file ACLs. |
| **Works on every GPU** | Auto-detects AMD, Intel, hybrid dual-GPU and NVIDIA proprietary drivers, picking zero-copy Mesa DMABUF when available and explicit D-Bus SHM on NVIDIA proprietary-only hosts. |
| **Works on every Linux distro** | Universal `setup.sh` supports Arch/CachyOS, Debian/Ubuntu/Mint/Pop!_OS, Fedora/RHEL/Nobara, openSUSE, Void and generic Linux, including UFW and firewalld NAT rules. |
| **German keyboard first** | Hardware QNUM XT scancodes preserve ISO keys (`< > |`, AltGr, `ä`, `ö`, `ü`, `ß`, `@`, `€`) with a clear `Right Ctrl` capture release key. |
| **Zaziki UI theme** | Dark, clean, keyboard-first interface with every color, font, spacing and reduced-motion rule in a single swappable CSS file. |

## What VKing manages

| Area | Examples / Hardware | How VKing handles it |
| --- | --- | --- |
| VM lifecycle | Start, Shut Down (ACPI), Reboot, Pause, Resume, Save State, Force Off, Delete | Native `virt` calls on worker thread; real-time updates from `virConnectDomainEventRegisterAny` |
| Live telemetry | CPU %, RAM used/total, disk read/write, network RX/TX | One 1 Hz `virConnectGetAllDomainStats` call, paused when window is hidden |
| VM display | D-Bus P2P DMABUF, D-Bus SHM (`ScanoutMap`), raw copy, RFB 3.8 VNC | `VmPaintable` + `GtkGraphicsOffload`, debounced guest resize, `F11` chrome-free fullscreen, collapsible sidebar (`Ctrl+B`) |
| Input, clipboard, audio | German ISO/AltGr keyboard, relative/absolute mouse, opt-in per-VM UTF-8 clipboard, sound | QNUM hardware scancodes, opt-in focus-gated `org.qemu.Display1.Clipboard` (off by default), off-thread `cpal` playback with mute toggle |
| New VMs (4-step wizard) | Linux & Windows 11 from ISO (`virtio-win` prompt for Windows), disk in a folder you pick | Probes QEMU, libvirt, OVMF, `swtpm`, `io_uring`, GPU drivers and btrfs CoW; checks the disk folder before use; explains every downgrade |
| Windows auto-install | Windows 11 Home/Pro/Education, local account | Answer file + ISO built in Rust, uploaded via libvirt, account asked in a popup on first start, disc deleted after setup |
| Hardware editing | CPU, RAM, Display/3D & render node, disks/ISOs, NICs/queues, USB passthrough, `virtiofs` shared folders (read-only by default), boot order | Span-based surgical XML edits (`roxmltree`), plus `JetBrains Mono` raw XML editor validated via `VIR_DOMAIN_DEFINE_VALIDATE` |
| Snapshots | Internal & external domain snapshots | List, create, confirmed restore and confirmed delete |
| Host readiness | `/dev/kvm`, `libvirtd`, groups, `default` network, UFW/IPv4 forwarding, OVMF, GPU driver, btrfs CoW | First-start and on-demand Setup Check with exact distro-specific copyable fix commands |

## Architecture

```mermaid
flowchart LR
    UI["VKing UI (crates/app)<br/>GTK 4 · Zaziki UI"] <-->|"async-channel"| CORE["Core (crates/core)<br/>Backend trait · Surgical XML"]
    UI --> DISP["Display (crates/display)<br/>GdkDmabufTexture · SHM · VNC · Audio"]
    CORE --> WORKER["Libvirt Worker Thread<br/>Bulk 1 Hz stats · Auto pools/networks"]
    CORE --> EVENTS["Isolated poll(2) Event Loop<br/>virEventRegisterImpl"]
    WORKER <--> LIBVIRT[("libvirtd / QEMU<br/>qemu:///system")]
    EVENTS <-->|"Domain lifecycle push"| LIBVIRT
    DISP <-->|"virDomainOpenGraphicsFD<br/>SO_PEERCRED P2P D-Bus"| LIBVIRT
```

- **Three Cargo crates (`core`, `display`, `app`)** keep `vmui-core` completely free of GTK dependencies behind a `Backend` trait ready for future backends (e.g., Proxmox).
- **UI thread never touches libvirt.** Every hypervisor operation runs off-thread; a runtime watchdog logs any UI callback exceeding 8 ms.
- **Isolated `poll(2)` libvirt event loop** (`vking-libvirt-events`) prevents contention with GTK 4's `GMainContext` and receives external `virt-manager` / `virsh` state changes within a second.
- **`qemu-display` + `zbus` over `libmks`** allows atomic listener registration (`Listener`, `ScanoutDMABUF2`, `Map`) with zero race conditions and explicit DMABUF error diagnostics.
- **Single-file theme** ([`crates/app/assets/zaziki-theme.css`](crates/app/assets/zaziki-theme.css)) keeps colors, fonts (`M PLUS Rounded 1c`, `M PLUS 1p`, `JetBrains Mono`), spacing and reduced-motion rules swappable in one place.

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the full threading and surgical XML design.

## Quick start

One-command install works across **Arch / CachyOS / Manjaro / EndeavourOS** (`pacman`), **Debian / Ubuntu / Linux Mint / Pop!_OS** (`apt`), **Fedora / RHEL / Nobara** (`dnf`), **openSUSE** (`zypper`), **Void Linux** (`xbps`), and generic Linux:

```bash
git clone https://github.com/zazikii/VKing.git
cd VKing
./setup.sh
```

`setup.sh` never runs as root (using `sudo` only where required). It installs native dependencies and distro `rustup` (falling back to SHA-256-verified `rustup-init` if needed), enables libvirt (`systemd`, `OpenRC`, or `runit`), adds your user to `libvirt` and `kvm`, configures the `default` NAT network and `default` storage pool, opens narrow DHCP/DNS and NAT route rules on `virbr0` in **UFW** or **firewalld** if active (leaving `ip_forward` managed by libvirt), checks btrfs CoW on `/var/lib/libvirt/images` (asking before touching anything), and installs `~/.local/bin/vking` plus icon and desktop launcher.

To update later, open **Settings → Updates** inside VKing (`Ctrl + ,`) to check and update directly from [github.com/zazikii/VKing](https://github.com/zazikii/VKing) (auto-cloning to `~/.local/share/vking/src` if needed), or run from a terminal:

```bash
./update.sh           # fast pull from GitHub + release rebuild + atomic reinstall
./update.sh --system  # also re-run host, firewall and libvirt setup checks
./update.sh --check   # run fmt, clippy (-D warnings) and tests before install
```

### Manual installation (by distro)

<details>
<summary>Expand package commands for Arch, Debian/Ubuntu, Fedora, openSUSE and Void</summary>

```bash
# Arch / CachyOS / EndeavourOS / Manjaro
sudo pacman -S --needed base-devel pkgconf rustup gtk4 libvirt qemu-desktop \
  edk2-ovmf swtpm virtiofsd dnsmasq iptables-nft usbredir alsa-lib acl dmidecode ttf-jetbrains-mono

# Debian / Ubuntu (24.04+) / Linux Mint / Pop!_OS
sudo apt update && sudo apt install -y build-essential pkg-config curl \
  libgtk-4-dev libvirt-dev libvirt-daemon-system libvirt-clients qemu-system-x86 qemu-utils \
  ovmf swtpm swtpm-tools virtiofsd dnsmasq-base libusbredirhost-dev libusb-1.0-0-dev libasound2-dev acl dmidecode fonts-jetbrains-mono

# Fedora / RHEL / Nobara
sudo dnf install -y gcc gcc-c++ make pkgconf-pkg-config gtk4-devel libvirt libvirt-devel \
  libvirt-daemon-kvm qemu-kvm qemu-ui-dbus qemu-device-display-virtio-gpu-gl qemu-audio-dbus \
  edk2-ovmf swtpm swtpm-tools virtiofsd dnsmasq usbredir-devel alsa-lib-devel acl dmidecode jetbrains-mono-fonts

# openSUSE Tumbleweed / Leap
sudo zypper install -y gcc gcc-c++ make pkg-config gtk4-devel libvirt libvirt-devel \
  libvirt-daemon-qemu qemu-x86 qemu-ovmf-x86_64 swtpm virtiofsd dnsmasq usbredir-devel \
  alsa-devel acl dmidecode jetbrains-mono-fonts

# Void Linux
sudo xbps-install -Sy base-devel pkg-config curl gtk4-devel libvirt libvirt-devel \
  qemu edk2-ovmf swtpm dnsmasq usbredir-devel alsa-lib-devel acl dmidecode font-jetbrains-mono-ttf
```

Then enable libvirt, group membership and build:

```bash
sudo systemctl enable --now libvirtd.service
sudo usermod -aG libvirt,kvm "$USER"
# Log out and back in (or run `newgrp libvirt`)

rustup default stable
cargo build --release --bin vking
./target/release/vking
```

</details>

## GPU and display model

VKing probes `/sys/class/drm/renderD*/device/{vendor,driver,boot_vga}` and picks the best working graphics path automatically:

| Host GPU | Kernel driver | Default Linux VM display |
| --- | --- | --- |
| AMD (e.g. RX 9070 XT, Radeon iGPU) | `amdgpu` / `radeon` | D-Bus P2P + 3D VirGL + zero-copy DMABUF (prefers primary `boot_vga=1`) |
| Intel (Arc or iGPU) | `xe` / `i915` | D-Bus P2P + 3D VirGL + zero-copy DMABUF |
| Hybrid / Dual-GPU (NVIDIA + AMD/Intel) | `nvidia` + Mesa | Automatically selects the AMD/Intel Mesa render node for 3D VirGL + DMABUF |
| NVIDIA proprietary only (e.g. RTX 3080) | `nvidia` | D-Bus P2P 2D shared memory (`ScanoutMap`), with explicit notice in UI and Setup Check |
| NVIDIA open-source | `nouveau` | D-Bus P2P + 3D VirGL + DMABUF |
| Legacy VNC VMs | Any | Native RFC 6143 VNC fallback with QEMU Extended Key Event (`-258`) |

```text
1. Open domain graphics socket via virDomainOpenGraphicsFD (SKIPAUTH).
2. Authenticate P2P D-Bus with SO_PEERCRED peer UID (works with nobody / qemu / libvirt-qemu).
3. Register Listener + ScanoutDMABUF2 + Map atomically before RegisterListener completes.
4. Import DMABUF FDs via GdkDmabufTextureBuilder inside GtkGraphicsOffload -> GtkPicture.
   - If DMABUF import fails, log full fourcc/modifier diagnostics and surface an explicit HUD error.
5. On 2D D-Bus VMs, read shared framebuffers safely via ScanoutMap (pread) or raw Scanout/Update.
6. Forward physical QNUM scancodes, pointer coordinates, guest resize (SetUIInfo), clipboard and cpal audio.
```

Key properties:

- **No silent fallback.** If DMABUF fails to import or only the proprietary `nvidia` driver is present, VKing states why clearly instead of quietly degrading.
- **One-click recovery for existing VMs.** If an imported or previously created VM hits `EGL_NOT_INITIALIZED` on Start, a button on the banner offers to switch to an available Mesa render node or cleanly transition to 2D D-Bus SHM (including libvirt 12 `virtio-vga-gl` and Venus `<qemu:override>` cleanup).
- **No clipping on tiled compositors.** Non-homogeneous stacks, ellipsized HUD/header bars, `ContentFit::Contain` scaling and a collapsible sidebar (`Ctrl+B`) keep the full VM screen reachable even on narrow Hyprland tiles.

Full transport details are in [docs/DISPLAY.md](docs/DISPLAY.md).

## VM defaults and compatibility

Every default is checked against installed QEMU, libvirt and host GPU driver support; unsupported features fall back to the next best option and record a `<vmui:fallback-note>`, listed under **Notes (n)** in the VM's title row.

| Setting | Linux default | Windows 11 default |
| --- | --- | --- |
| Machine & firmware | Q35 + UEFI (OVMF) | Q35 + UEFI + Secure Boot with Microsoft keys (`enrolled-keys`); without such firmware (e.g. Arch's `edk2-ovmf`), Secure Boot firmware without enrolled keys |
| CPU | `host-passthrough` | `host-passthrough` + Hyper-V enlightenments + `hypervclock` |
| Disk | VirtIO, dedicated I/O thread, `cache=none`, `io=io_uring` (fallback `native`), `discard=unmap` | Same + optional `virtio-win` driver ISO prompt |
| Network | VirtIO `vhost` on `default`, `min(vcpus, 8)` queues | VirtIO `vhost` on `default`, `min(vcpus, 8)` queues |
| Memory backing | `memfd` shared (ready for `virtiofs` shared folders) | `memfd` shared |
| GPU / 3D | VirtIO-GPU `accel3d='yes'` + `blob='on'` on Mesa GPUs; opt-in experimental Vulkan Venus (`<qemu:override>`) | 2D VirtIO-GPU (3D disabled by default and clearly noted in UI) |
| TPM | Not required | TPM 2.0 emulator (`swtpm`, `tpm-crb`) |

> [!TIP]
> On **btrfs**, disabling copy-on-write on `/var/lib/libvirt/images` (`sudo chattr +C /var/lib/libvirt/images`) avoids heavy `.qcow2` fragmentation and speeds up disk I/O, at the trade-off of disabling btrfs data checksums for newly created files in that folder. Both `setup.sh` and the Create VM wizard explain this trade-off and let you decide.

### Disk folder

New disks go to `/var/lib/libvirt/images` unless you pick another folder in step 2 of the Create VM wizard. The field starts with the default from **Settings → Default VM disk storage directory**. VKing makes each folder a libvirt `dir` storage pool (`vking-<folder>`), so libvirt creates the disks and can delete them with the VM.

Before a disk is created, VKing checks the folder and refuses it with the reason and the fix if:

- it does not exist, is not a folder, is on a read-only filesystem, or you can't write to it;
- it has less free space than the full disk size (a `.qcow2` grows up to that size);
- under `qemu:///system`, QEMU's account (the one libvirt reports, for example `libvirt-qemu`) can't enter it, or the drive is exFAT, FAT or NTFS (including `ntfs-3g`/`exfat-fuse` FUSE mounts), which can't hand the disk file to that account.

Drives that your desktop auto-mounts under `/run/media/<user>` or `/media/<user>` fail the QEMU check. Mount the drive under `/mnt` instead ([Troubleshooting](docs/TROUBLESHOOTING.md#vm-disks-on-another-drive)). Libvirt's own `/var/lib/libvirt/images` only gets the read-only and free-space checks. If you keep the default, the one change is that VKing now refuses a disk larger than the free space there.

## Keyboard shortcuts and CLI

| Shortcut | Action |
| --- | --- |
| `Ctrl + N` | Create new VM |
| `Ctrl + B` | Toggle VM list sidebar |
| `Ctrl + F` | Focus VM search filter |
| `Ctrl + ,` | Open Settings & Updates |
| `Up` / `Down` | Navigate VM list |
| `Alt + 1` / `2` / `3` | Switch Screen / Edit / Snapshots tab |
| `F11` | Toggle chrome-free fullscreen VM screen |
| `Right Ctrl` | Release captured mouse and keyboard from VM |
| `?` | Show keyboard shortcuts reference |
| `Escape` | Close modal dialog |

CLI flags and environment variables:

```bash
vking --uri qemu:///system        # connect to a local libvirt URI (default: qemu:///system)
vking --version                   # print installed VKing version
vking --bench-startup             # measure cold start to usable VM list and RSS, then exit
vking --bench-idle                # measure idle CPU over 10 s with the window open, then exit
RUST_LOG=info vking               # control tracing verbosity (error, warn, info, debug, trace)
```

## Benchmarks

Built with `cargo build --release --bin vking` (LTO thin, stripped binary: **4.3 MB**).

| Metric | Target | VKing (`test:///default`, macOS arm64) | VKing (Linux Wayland / Hyprland) | `virt-manager` (same machine) |
| --- | --- | --- | --- | --- |
| Start to usable VM list | `< 300 ms` | **199.6 ms** median (191.0 – 249.5 ms) | Run `./scripts/bench.sh` | Run `./scripts/bench.sh` |
| Memory (no VM screen open) | `< 150 MB` | **109.1 MB** median RSS (108.9 – 109.6 MB) | Run `./scripts/bench.sh` | Run `./scripts/bench.sh` |
| Idle CPU (window hidden) | `~ 0%` | Worker sleeps in blocking `recv()` | Run `./scripts/bench.sh` | Run `./scripts/bench.sh` |
| Idle CPU (window open) | `< 0.5%` of one core | Run `vking --bench-idle` | **0.05%** (1 running test VM), **0.03%** (no VMs), KDE Plasma Wayland 120 Hz | — |
| UI thread max callback | `< 8 ms` | **0 stalls > 8 ms** (runtime watchdog) | Verified live via watchdog | — |
| VM screen (DMABUF) | Monitor Hz, 0 CPU copy | Linux-only (`GdkDmabufTexture`) | Run `step0-probe` / VKing on Mesa GPU | SPICE/VNC baseline |

```bash
# Side-by-side startup and RSS benchmark
./scripts/bench.sh

# Standalone Step 0 DMABUF display probe (logs DMABUF vs SHM, FPS and CPU %)
cd step0-probe
cargo run --release -- --iso /path/to/linux-live.iso
```

## Safety and security

- **Never runs as root (and `libvirt` group equivalence).** `vking` exits immediately if `geteuid() == 0`; hypervisor operations go through `libvirtd` via polkit or the `libvirt` group. Keep in mind that membership in the `libvirt` group is **root-equivalent** on the host.
- **No silent ACL changes.** VKing never runs `setfacl` automatically on VM start, never opens up `$HOME` (or its parents), refuses hidden dot-paths (`.ssh`, `.gnupg`, `.config`), and refuses the shared `nobody` account. Only for read-only media (`cdrom` / `<readonly/>`) declared in the VM XML outside a `0700` `$HOME` with a dedicated QEMU user (`libvirt-qemu` / `qemu`) does an explicit banner button offer read-only (`r--`) access, persisting grants in `~/.local/state/vking/acl-grants.tsv` and revoking them on VM deletion (including after restart).
- **Read-only shared folders by default.** Because `virtiofsd` runs as host root under `qemu:///system`, new `virtiofs` shares default to `<readonly/>` (requires libvirt 11.0+), warn about guest root access, refuse `/`, and require explicit confirmation for `$HOME`, sensitive system directories (`/etc`, `/root`, `/var`, `/boot`, `/proc`, `/sys`, `/dev`, `/run`), and hidden dot-paths.
- **Opt-in, focus-gated clipboard sharing.** Clipboard sync is **off by default** per VM, stored outside VM XML in `~/.config/vking/clipboard.conf` (so imported VMs cannot opt themselves in), and gates both host-to-guest and guest-to-host sync on VM screen focus.
- **Local-only URIs & validated frames.** VKing v1 rejects remote `--uri` values (accepting only `qemu:///system`, `qemu:///session`, and `test:///default`), reads D-Bus SHM frames via `pread` (no `mmap` `SIGBUS`), caps total frame size at `8192 × 8192` (256 MiB), and drains oversized VNC `ServerCutText` safely.
- **Narrow host firewall rules.** When UFW is active, `setup.sh` allows only DHCP (`67/udp`), DNS (`53/udp,tcp`), and NAT route forwarding on `virbr0` without exposing other host ports to VMs.
- **Explicit destructive confirmations & disk safety.** Force Off, Delete VM, Snapshot Restore and Snapshot Delete always require confirmation; deleting a VM preserves all disk files unless you explicitly check the box listing the exact paths to delete.
- **Safe test isolation.** `cargo test --workspace` targets libvirt's in-memory `test:///default` driver; live KVM tests only touch domains prefixed with `vking-test-` or `vmui-test-`.

See [SECURITY.md](SECURITY.md) for vulnerability reporting and security policy details.

## Documentation

- [Architecture](docs/ARCHITECTURE.md) — crates, threading model, isolated `poll(2)` event loop, surgical XML patcher and `Backend` trait.
- [Display & graphics pipeline](docs/DISPLAY.md) — QEMU P2P D-Bus, `SO_PEERCRED`, DMABUF offload, GPU driver matrix, German QNUM keymap and audio.
- [Troubleshooting](docs/TROUBLESHOOTING.md) — UFW/firewalld `virbr0` DHCP & NAT, NVIDIA `EGL_NOT_INITIALIZED`, `$HOME` ISO ACLs, storage pools, VM disks on another drive and btrfs CoW.
- [Implementation plan](plan.md) — milestones, library decisions (`qemu-display` vs `libmks`) and version 1 scope.
- [Contributing](CONTRIBUTING.md) — distro dev dependencies, engineering rules and PR checklist.
- [Security policy](SECURITY.md) — security model and private advisory reporting.

## Development

```bash
bash -n setup.sh update.sh scripts/bench.sh scripts/bump-version.sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --bin vking
```

The automated test suite covers libvirt lifecycle and event push, visibility-gated bulk stats, snapshot round-trips, automatic storage pool provisioning and unique disk naming, disk folder checks (free space, POSIX ACLs, exFAT, one pool per folder), host capability XML parsing, Linux/Windows 11/Venus/NVIDIA/dual-GPU XML generation, surgical XML preservation (including `virt-manager` metadata, PCI addresses and libvirt 12 `virtio-vga-gl`), German ISO/AltGr QNUM scancodes, and letterboxed pointer mapping.

### Source layout

| Path | Responsibility |
| --- | --- |
| `crates/core/src/backend.rs` | Hypervisor-agnostic `Backend` trait and `BackendEvent` stream. |
| `crates/core/src/libvirt/` | Dedicated worker thread, isolated `poll(2)` event loop, bulk stats, local URI guard, auto-pools/networks. |
| `crates/core/src/xml_patch.rs` | Span-based surgical domain XML editor preserving untouched `virt-manager` XML. |
| `crates/core/src/storage.rs` | Disk folder checks: exists, writable, free space, and QEMU's account can enter it (mode bits + POSIX ACLs, exFAT/FAT/NTFS). |
| `crates/core/src/capabilities.rs` | Host KVM, OVMF, `io_uring`, GPU driver (`amdgpu`/`xe`/`i915`/`nvidia`), btrfs CoW and QEMU ACL helpers. |
| `crates/core/src/vm_builder.rs` | Linux, Windows 11 and experimental Venus `<qemu:override>` XML generator. |
| `crates/core/src/setup_check.rs` | Distro-aware first-start readiness checks and fix commands. |
| `crates/display/src/dbus.rs` | QEMU P2P D-Bus session (`SO_PEERCRED`), atomic listener, clipboard and audio wiring. |
| `crates/display/src/paintable.rs` | `VmPaintable` (`GdkDmabufTextureBuilder`, SHM `ScanoutMap`, raw copy, explicit errors). |
| `crates/display/src/vnc.rs` | Native RFB 3.8 VNC fallback with QEMU Extended Key Event (`-258`). |
| `crates/display/src/keymap.rs` | Physical German ISO / AltGr QNUM XT scancode translation. |
| `crates/display/src/audio.rs` | Dedicated `cpal` audio playback thread with mute control. |
| `crates/display/src/widget.rs` | Embeddable `VmDisplayWidget` with `GtkGraphicsOffload`, HUD, resize and `Right Ctrl` release. |
| `crates/app/src/` | Zaziki UI main window, VM list, Create VM wizard, Edit VM, Snapshots, Setup Check and dialogs. |
| `crates/app/assets/` | `zaziki-theme.css` single-file theme and `vking-logo.png` icon. |
| `step0-probe/` | Standalone DMABUF display probe for verifying live GPU frames, FPS and CPU usage. |
| `setup.sh` / `update.sh` | Universal Linux installer and fast updater. |

## Contributing

This is an early project. Bug reports, hardware/driver test reports (especially AMD, Intel and NVIDIA Wayland setups), security reviews and pull requests are welcome.

1. Fork the repository.
2. Create a focused branch.
3. Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace`.
4. Add tests for behavior changes (against `test:///default`).
5. Open a pull request describing the problem and the fix.

See [CONTRIBUTING.md](CONTRIBUTING.md) for engineering guidelines and distro dependencies.

## License

VKing is licensed under the **MIT License**.

You may use, study, modify, redistribute and build upon it freely under the terms in [LICENSE](LICENSE).

Copyright (c) 2026 Zaziki.

Repository: [github.com/zazikii/VKing](https://github.com/zazikii/VKing)
