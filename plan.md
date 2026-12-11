# `VKing` Implementation Plan

Application name: `VKing` (stored in a single constant `vmui_core::APP_NAME`, binary `vking`, icon `crates/app/assets/vking-logo.png`).

## Key Technical Choices

- **Display protocol stack:** `qemu-display` (`0.2.1`, MIT) + `zbus` (`5.19`, MIT) + native GTK4 `GdkDmabufTextureBuilder` / `GtkGraphicsOffload` widget instead of generating bindings for `libmks`. `libmks` is still `1.0.alpha`, has no crates.io Rust bindings, is not in Arch official repos (AUR `-git` only), and hides scanout transport / DMABUF failure details inside private C types. Our custom `zbus` listener registers `Listener`, `Listener.Unix.ScanoutDMABUF2` (preserving `x`, `y`, `backing_width`, `backing_height`), and `Listener.Unix.Map` atomically before `RegisterListener` completes to avoid `qemu-display 0.2.1`'s registration race.
- **VNC fallback:** Native Rust RFC 6143 (RFB 3.8) client inside `display` supporting `virDomainOpenGraphicsFD` Unix sockets and localhost TCP, Raw/CopyRect encodings, dynamic resize (`SetDesktopSize`), clipboard, and QEMU Extended Key Event (`-258`) for German hardware scancodes — zero extra C library dependencies.
- **Audio playback:** `cpal` (`0.18`, Apache-2.0) driven by QEMU D-Bus `org.qemu.Display1.Audio` output listener, keeping audio decoding/buffering off the GTK main thread.
- **Surgical XML editing:** Span-based byte-range patching using `roxmltree` (`0.21`) so editing CPU, RAM, disks, network, USB devices, virtiofs shared folders, or boot order splices only the affected XML spans and leaves all untouched XML (comments, namespaces, `<qemu:override>`, `virt-manager` metadata) byte-for-byte identical. Raw XML edits validate via `virDomainDefineXMLFlags(..., VIR_DOMAIN_DEFINE_VALIDATE)` before saving.
- **Libvirt threading & stats:**
  - Dedicated isolated `poll(2)` libvirt event-loop thread (`virEventRegisterImpl` + `virConnectDomainEventRegisterAny` via `virt-sys`, avoiding GLib default `GMainContext` contention with GTK4) pushes lifecycle events immediately to the UI and joins cleanly on shutdown.
  - Dedicated libvirt worker thread executes all commands and the 1 Hz bulk `virConnectGetAllDomainStats` call (paused automatically whenever the VM list window is hidden/minimized).
  - UI thread never calls libvirt directly.
- **Release key:** `Right Ctrl` (clearly displayed in the VM screen HUD bar) releases keyboard/mouse capture and focus cleanly without colliding with Hyprland (`Super`) or German `AltGr`.
- **Theme architecture:** All Zaziki UI colours, fonts (`M PLUS Rounded 1c`, `M PLUS 1p`, `JetBrains Mono`), radii, and spacing live in one swappable theme file (`crates/app/assets/zaziki-theme.css`).
- **Host testing boundary:** Development on this host runs full `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`, and real `libvirt` (`test:///default`) integration tests; live KVM/DMABUF/Wayland/Hyprland verification and side-by-side `virt-manager` benchmarks are run on CachyOS (RX 9070 XT / RTX 3080) using `setup.sh` and `scripts/bench.sh`.

---

## Milestones

### Milestone 1 — Workspace, `core` Backend, Libvirt Worker/Events & Bulk Stats
- Cargo workspace with three crates: `crates/core` (no GTK), `crates/display`, `crates/app` (binary `vmui`).
- `Backend` trait + `LibvirtBackend` with dedicated worker thread, dedicated event-loop thread (`virConnectDomainEventRegisterAny`), single bulk `virConnectGetAllDomainStats` reader with delta rate calculation (CPU %, RAM, disk read/write, net rx/tx), and full VM lifecycle controls (`start`, `shutdown`, `reboot`, `pause`, `resume`, `save_state`, `force_off`, `delete`).
- Automated test suite against `test:///default`.
- **Runnable result:** `vmui` launches a minimal GTK4 window listing domains from `qemu:///system` (or `--uri test:///default`) with live state events, live bulk stats, and working power controls.

### Milestone 2 — Zaziki UI Theme, Full VM List, Visibility Gating & Safety Dialogs
- Single-file Zaziki UI theme (`zaziki-theme.css` + `theme.rs`): near-black surfaces, near-white text, muted status accents, icon + word + colour state badges, `<= 150ms` transitions, expressive empty-state animation respecting `gtk-enable-animations` (reduced motion).
- Rich VM list & detail view with live CPU, RAM, disk, and network rates, full keyboard navigation, and shortcut overlay (`?`).
- Visibility-aware stats pause when window is hidden/minimized (~0% idle CPU).
- Non-root guard and confirmation dialogs for Force Off and Delete VM (listing exact disk file paths with an unchecked-by-default delete-disks checkbox).
- **Runnable result:** Full Zaziki UI desktop manager displaying existing `virt-manager` VMs with live metrics, keyboard navigation, and safe power/delete controls.

### Milestone 3 — `display` Crate: DMABUF / SHM / VNC Screen, Keyboard, Resize, Clipboard & Audio
- `VmDisplayWidget` supporting:
  - P2P D-Bus via `virDomainOpenGraphicsFD` (`SO_PEERCRED` UID auth) + zero-copy `GdkDmabufTexture` / `GtkGraphicsOffload` (loud diagnostics, never silent fallback).
  - Explicit D-Bus `ScanoutMap` (SHM) and `Scanout` (copy) paths.
  - Native RFB 3.8 VNC fallback (over `virDomainOpenGraphicsFD` or localhost TCP) with QEMU Extended Key Event (`-258`).
  - Embedded and fullscreen (`F11`) modes, debounced guest resize (`SetUIInfo` / `SetDesktopSize`), `Right Ctrl` release key HUD, German QNUM hardware keycodes, bidirectional D-Bus clipboard sync, and D-Bus audio playback (`cpal`) with mute toggle.
- **Runnable result:** Open any running VM's screen inside `vmui` (embedded or fullscreen) with working mouse, German keyboard, resize, clipboard, sound, and explicit transport/FPS telemetry.

### Milestone 4 — Surgical XML Patcher & Edit VM Panel
- `core::xml_patch` span-based XML editor + round-trip preservation tests (verifying `virt-manager` XML, comments, namespaces, and `<qemu:override>` survive untouched).
- Edit VM UI: CPU, RAM, disks/ISOs, network & multiqueue, USB host device passthrough, virtiofs shared folders, boot order, and a `JetBrains Mono` raw XML editor validated via `VIR_DOMAIN_DEFINE_VALIDATE` before saving.
- **Runnable result:** Edit any existing `virt-manager` or `vmui` VM cleanly without breaking or losing external XML settings.

### Milestone 5 — Create VM Wizard (4 Steps) & Host Capability Probing
- `core::capabilities` probes libvirt domain capabilities, KVM, OVMF, `io_uring`, VirtIO-GPU 3D/blob, `swtpm`, `virtiofsd`, DRI render nodes, and btrfs CoW on the image directory; auto-downgrades unsupported defaults and records fallback reasons for VM details.
- 4-step wizard: (1) ISO + Linux / Windows 11 (+ `virtio-win` ISO prompt & explicit no-3D notice for Windows), (2) Resources + qcow2 creation via libvirt storage pool API + btrfs CoW prompt, (3) Acceleration & experimental Vulkan Venus (`<qemu:override>`) toggle, (4) Review & Start.
- **Runnable result:** Create and boot Linux and Windows 11 VMs from ISOs in 4 steps with verified defaults.

### Milestone 6 — Snapshots & First-Start Setup Check
- Snapshot manager (`list`, `create`, `restore` with confirmation, `delete` with confirmation) backed by libvirt snapshot APIs and tested on `test:///default`.
- First-start (and on-demand) Setup Check covering KVM, libvirt daemon, user permissions / non-root, `default` network, UEFI firmware (OVMF), and btrfs CoW, showing exact copyable fix commands for every issue.
- **Runnable result:** Manage VM snapshots safely and run the interactive setup check inside `vmui`.

### Milestone 7 — Performance Instrumentation, `README.md`, `setup.sh` & Polish
- Built-in startup latency & RSS measurement (`--bench-startup`), UI-thread >8 ms frame/callback stall detector (debug/bench mode), and `scripts/bench.sh` for side-by-side release comparison against `virt-manager`.
- Complete `README.md` with fresh-CachyOS build/run instructions and real measured numbers.
- Final `setup.sh` verification, full `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace`.
- **Runnable result:** Production-ready Version 1 `vmui` installable via `./setup.sh` or README commands.
