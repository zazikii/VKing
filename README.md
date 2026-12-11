<p align="center">
  <img src="crates/app/assets/vking-logo.png" width="96" height="96" alt="VKing Logo"/>
</p>

<h1 align="center">VKing</h1>

<p align="center">
  Fast, native KVM/QEMU virtual machine manager for Linux built with Rust, GTK 4, libvirt, and zero-copy QEMU D-Bus DMABUF display.
</p>

---

## Fresh CachyOS / Arch Linux Install

### One-command setup & install

```bash
git clone https://git.zaziki.dev/Zaziki/VKing.git
cd VKing
./setup.sh
```

To update later:

```bash
./update.sh           # fast git pull + release rebuild + reinstall
./update.sh --system  # also re-run system/firewall/libvirt setup checks
```

`setup.sh` never runs as root (invoking `sudo` only where required), installs all `core`/`extra` dependencies, initializes Rust stable, checks `/dev/kvm`, GPU render nodes (`/dev/dri/renderD*`), libvirt, user groups, the `default` NAT network, and btrfs copy-on-write (explaining the performance vs. checksums trade-off before making any change), then builds and installs `~/.local/bin/vking`, `~/.local/share/icons/hicolor/512x512/apps/vking.png`, and `~/.local/share/applications/vking.desktop`.

### Manual build & run

```bash
# 1. Install native packages (all from Arch/CachyOS official core/extra repos)
sudo pacman -S --needed \
  base-devel pkgconf rustup gtk4 libvirt qemu-desktop \
  edk2-ovmf swtpm virtiofsd dnsmasq iptables-nft usbredir \
  dmidecode ttf-jetbrains-mono

# 2. Ensure Rust stable (>= 1.92)
rustup default stable
rustup component add rustfmt clippy

# 3. Enable libvirt, add your user to the libvirt group, and activate default NAT
sudo systemctl enable --now libvirtd.service
sudo usermod -aG libvirt,kvm "$USER"
sudo virsh net-start default || true
sudo virsh net-autostart default || true
# Log out and back in (or run `newgrp libvirt` in the current shell)

# 4. Build, lint, test, and run VKing
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --bin vking
./target/release/vking
```

> **Optional fonts for Zaziki UI:** Headings use `M PLUS Rounded 1c`, body text uses `M PLUS 1p`, and metrics/XML use `JetBrains Mono` (`ttf-jetbrains-mono`). All colours, fonts, spacing, and transitions live in one swappable file: [`crates/app/assets/zaziki-theme.css`](crates/app/assets/zaziki-theme.css).

---

## Architecture

Cargo workspace with three crates:

| Crate | Purpose |
|---|---|
| [`crates/core`](crates/core) (`vmui-core`) | Hypervisor `Backend` trait, `LibvirtBackend` (worker thread + isolated `poll(2)` libvirt event loop thread + 1 Hz visibility-gated bulk `virConnectGetAllDomainStats`), span-based surgical XML patcher (`roxmltree`), host capability prober, VM XML builder, and Setup Check. **Zero GTK dependencies.** |
| [`crates/display`](crates/display) (`vmui-display`) | Native GTK 4 VM screen widget: QEMU P2P D-Bus via `virDomainOpenGraphicsFD` (`SO_PEERCRED` peer UID auth) → zero-copy Linux `GdkDmabufTexture` + `GtkGraphicsOffload`; explicit D-Bus SHM (`ScanoutMap`) and raw-copy fallbacks (never silently hides DMABUF import errors); native RFB 3.8 VNC fallback with QEMU Extended Key Event (`-258`); German QNUM hardware scancodes; dynamic guest resize; bidirectional clipboard; off-thread `cpal` audio playback. |
| [`crates/app`](crates/app) (`vking`) | GTK 4 Zaziki UI desktop interface (no libadwaita, no webview, no `virsh`/`virt-install` runtime calls). |

- **UI thread never touches libvirt.** All libvirt operations execute on a dedicated worker thread and push results over `async-channel`.
- **Event-driven state updates.** An isolated `poll(2)` libvirt event loop (`virEventRegisterImpl` + `virConnectDomainEventRegisterAny`) runs on its own thread (`vking-libvirt-events`), avoiding any contention with GTK4's default `GMainContext` and pushing lifecycle changes from external tools (`virt-manager`, `virsh`) immediately.
- **Zero-polling hidden idle.** Bulk stats (`virConnectGetAllDomainStats`) run once per second only while the window is visible; when hidden or minimized, the libvirt worker blocks with zero wakeups.
- **Surgical XML editing.** Editing a VM splices only the byte ranges of changed XML elements, leaving untouched comments, `virt-manager` `<metadata>`, PCI addresses, namespaces, and `<qemu:override>` blocks byte-for-byte intact. Raw XML edits validate via `VIR_DOMAIN_DEFINE_VALIDATE` before saving.

---

## Version 1 Features

1. **VM list:** Name, icon + word + muted-colour state badge, live CPU %, RAM, disk I/O, and network I/O. Shows existing `virt-manager` VMs alongside VMs created in VKing.
2. **Power controls:** Start / Restore Saved, Shut Down (ACPI), Reboot, Pause / Resume, Save State (managed save), Force Off (confirmed), and Delete VM (confirmed, listing exact disk file paths and keeping disks by default unless explicitly checked).
3. **VM screen:** Embedded or chrome-free fullscreen (`F11`), debounced auto-resize to window, bidirectional clipboard sharing, sound with mute toggle, clear `Right Ctrl` capture release key, German ISO / AltGr scancode forwarding (`ä, ö, ü, ß, @, €, < > |`), and live transport/FPS telemetry.
4. **Create VM (4 steps):** Pick an ISO, choose Linux or Windows 11, adjust resources, and start. Probes host capabilities and downgrades unsupported defaults transparently with notes shown in VM details:
   - **Linux:** Q35, UEFI, `host-passthrough`, VirtIO disk with dedicated I/O thread (`cache=none`, `io=io_uring`, `discard=unmap`), VirtIO NIC with `min(vcpus, 8)` queues, shared `memfd` backing, VirtIO-GPU `accel3d='yes'` + `blob='on'`, plus an opt-in **Vulkan (Venus) Experimental** toggle using `<qemu:override>`.
   - **Windows 11:** Hyper-V enlightenments, TPM 2.0 (`swtpm`), Secure Boot, `virtio-win` driver ISO prompt, and 3D acceleration disabled by default (clearly noted in the UI).
   - **btrfs CoW check:** Detects btrfs with copy-on-write enabled on `/var/lib/libvirt/images`, explains the performance vs. checksums trade-off, and lets you decide.
5. **Edit VM:** CPU, RAM, disks/ISOs, network & queues, USB host device passthrough, `virtiofs` shared folders, boot order, and a `JetBrains Mono` raw XML editor validated before saving.
6. **Snapshots:** List, create, restore (confirmed), and delete (confirmed).
7. **First-start Setup Check:** Verifies KVM, libvirt, permissions, `default` network, UEFI firmware, and btrfs CoW, with one-click copyable fix commands for every issue.

---

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl + N` | Create new VM |
| `Ctrl + F` | Focus VM search filter |
| `Up` / `Down` | Navigate VM list |
| `Alt + 1` / `2` / `3` | Switch Screen / Edit / Snapshots tab |
| `F11` | Toggle fullscreen VM screen |
| `Right Ctrl` | Release captured mouse & keyboard from VM |
| `?` | Open keyboard shortcuts dialog |
| `Escape` | Close modal dialog |

---

## Performance & Benchmarks

### Release Build Measurements

Built with `cargo build --release --bin vking` (stripped binary size: **4.3 MB**).

| Metric | Target | VKing (`test:///default`, macOS arm64 host) | VKing (CachyOS Wayland / Hyprland) | `virt-manager` (same CachyOS machine) |
|---|---|---|---|---|
| Start to usable VM list | `< 300 ms` | **199.6 ms** median (5 runs: 191.0 – 249.5 ms) | Run `./scripts/bench.sh` on CachyOS | Run `./scripts/bench.sh` on CachyOS |
| Memory (no VM screen open) | `< 150 MB` | **109.1 MB** median RSS (108.9 – 109.6 MB) | Run `./scripts/bench.sh` on CachyOS | Run `./scripts/bench.sh` on CachyOS |
| Idle CPU (window hidden) | `~ 0%` | Worker sleeps in blocking `recv()` | Run `./scripts/bench.sh` on CachyOS | Run `./scripts/bench.sh` on CachyOS |
| UI thread max callback time | `< 8 ms` | **0 stalls > 8 ms** (runtime watchdog enabled) | Verified live via watchdog | — |
| VM screen (DMABUF) | Monitor Hz, 0 CPU copy | Linux-only (`GdkDmabufTexture`) | Run `step0-probe` / VKing on RX 9070 XT & RTX 3080 | SPICE/VNC baseline |

Run on your CachyOS machine to capture side-by-side numbers against `virt-manager` and verify live DMABUF zero-copy FPS/CPU on RX 9070 XT and RTX 3080:

```bash
./scripts/bench.sh
```

And to run the standalone Step 0 DMABUF display probe against a live Linux ISO:

```bash
cd step0-probe
cargo run --release -- --iso /path/to/linux-live.iso
# Optional GPU pinning:
# cargo run --release -- --iso /path/to/linux-live.iso --rendernode /dev/dri/renderD128
```

---

## Safety & Testing

- **Never runs as root:** `vking` exits immediately if `geteuid() == 0`.
- **Confirmation dialogs:** Required before Force Off, Delete VM, Snapshot Restore, and Snapshot Delete.
- **Disk safety:** Deleting a VM keeps all disk images unless you explicitly tick the checkbox listing the exact paths.
- **Automated tests:** `cargo test --workspace` runs against libvirt's in-memory `test:///default` driver (no KVM mutation); any live KVM probe strictly requires the `vking-test-` / `vmui-test-` name prefix.
