# Contributing to VKing

Thank you for your interest in contributing to **VKing**!

## Development Setup

### Arch Linux / CachyOS
```bash
./setup.sh --skip-system # if dependencies are already installed
# or install dependencies manually:
sudo pacman -S --needed base-devel pkgconf rustup gtk4 libvirt usbredir alsa-lib
```

### Ubuntu / Debian (24.04+)
```bash
sudo apt update
sudo apt install -y build-essential pkg-config libgtk-4-dev libvirt-dev libusbredirhost-dev libusb-1.0-0-dev libasound2-dev
```

### Fedora
```bash
sudo dnf install -y gcc pkgconf-pkg-config gtk4-devel libvirt-devel usbredir-devel alsa-lib-devel
```

## Workspace Layout

- `crates/core` (`vmui-core`) — Libvirt backend, `Backend` trait, capability probing, surgical XML editor, VM XML builder. **Must stay free of GTK dependencies.**
- `crates/display` (`vmui-display`) — GTK 4 VM screen widget (`GdkDmabufTexture`, `GtkGraphicsOffload`, QEMU P2P D-Bus, VNC fallback, German QNUM keymap, audio).
- `crates/app` (`vking`) — GTK 4 Zaziki UI desktop interface.

## Engineering Rules

1. **Never block the UI thread:** All libvirt and filesystem probing calls run on worker threads and send results back over channels.
2. **Never call `virsh` or `virt-install` at runtime:** Use the `virt` / `virt-sys` libvirt bindings directly.
3. **Surgical XML edits only:** Never regenerate an existing domain's XML from scratch — splice only affected byte ranges so `virt-manager` metadata, comments, PCI addresses, and `<qemu:override>` blocks survive untouched.
4. **Never fall back silently from DMABUF:** Always log and surface DMABUF import errors or GPU driver limitations visibly in the UI.
5. **Respect safety boundaries:** Never run as root; confirm Force Off, Delete VM, Snapshot Restore, and Snapshot Delete; keep disks on delete unless explicitly opted in.
6. **Always bump the version on user-facing changes:** `[workspace.package].version` in `Cargo.toml` is the single source of truth (exposed as `vmui_core::APP_VERSION` in the UI, Settings, and `--version`). Bump it via `./scripts/bump-version.sh <X.Y.Z>` whenever shipping new features or fixes.
7. **Licensing:** VKing is MIT-licensed. Do not copy GPL-licensed code into this repository.

## Before Opening a Pull Request

Run all checks locally and ensure they pass with zero warnings:

```bash
bash -n setup.sh update.sh scripts/bench.sh scripts/bump-version.sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Automated tests run against libvirt's in-memory `test:///default` driver and must not mutate host KVM VMs. Any opt-in live KVM test must only touch domains prefixed with `vking-test-` or `vmui-test-`.
