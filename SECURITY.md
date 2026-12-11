# Security Policy

## Security Model

VKing is designed to manage local KVM/QEMU virtual machines as a regular user with explicit trust boundaries between host and guest:

- **Never runs as root (and `libvirt` group equivalence):** `vking` refuses to start if `geteuid() == 0`. All privileged hypervisor operations go through `libvirtd` via polkit or the `libvirt` group. **Note:** membership in the `libvirt` group is root-equivalent on the host (because `libvirtd` runs as root and can attach host devices or files to guests); keep this in mind when running `setup.sh` or `usermod -aG libvirt`.
- **No automatic ACL grants:** VKing never runs `setfacl` automatically on VM start, never modifies `$HOME` (or any parent of `$HOME`), never falls back to the shared `nobody` account, and never grants read-write ACLs automatically. If QEMU reports `Permission denied` on an ISO outside a restricted `0700` `$HOME` and a dedicated QEMU account (`libvirt-qemu` / `qemu`) is detected, an explicit banner button offers to grant read-only (`r--`) access (naming the exact file and account, passing `--` before paths, and revoking tracked grants when the VM is deleted). Otherwise VKing instructs you to move the ISO into `/var/lib/libvirt/images/`.
- **Read-only shared folders by default:** Under `qemu:///system`, libvirt runs `virtiofsd` as host root, giving guest root host-root access inside shared folders. VKing defaults new `virtiofs` shares to `<readonly/>`, warns explicitly on the Shared Folders card (suggesting `nosuid,nodev` on the host), refuses `/`, and requires confirmation before sharing `$HOME` or any ancestor of `$HOME`.
- **Opt-in, focus-gated clipboard sharing:** Clipboard sync is **off by default** per VM (persisted in `<metadata>`) and toggled via the **Share clipboard** button in the VM screen HUD. Even when enabled, host clipboard changes are only forwarded while the VM screen has keyboard focus.
- **Local-only libvirt URIs:** VKing v1 only accepts `qemu:///system`, `qemu:///session`, and `test:///default` so local file operations can never act against a remote host's paths.
- **Validated display frames:** Frame dimensions, strides, and backing buffers from QEMU (DMABUF, SHM `ScanoutMap`, copy) and VNC are validated before `mmap` (via `fstat`) or `gdk::MemoryTexture::new`, and oversized VNC `ServerCutText` payloads are drained safely without desynchronizing the stream.
- **No webviews or runtime shell-outs:** Native Rust + GTK 4 only; no Electron, no Tauri, no `virsh` / `virt-install` calls at runtime, and every XML value is escaped via `xml_escape`.
- **Destructive actions confirmed:** Force Off, Delete VM, Snapshot Restore, and Snapshot Delete always require explicit confirmation; VM disks are preserved on deletion unless explicitly checked.

## Dependency Audit Note

CI audits `Cargo.lock` against RustSec on every push and pull request. Currently, `zvariant 5.15.1`, `zvariant_derive 5.15.1`, and `zbus_names 4.3.5` (pulled transitively by `zbus 5` / `qemu-display 0.2.1`) carry informational `unmaintained` advisories (`RUSTSEC-2026-0370`, `RUSTSEC-2026-0371`, `RUSTSEC-2026-0372`) because those crates were merged into `zbus 6`. VKing will migrate to `zbus 6` as soon as upstream `qemu-display` supports it.

## Reporting a Vulnerability

If you discover a security vulnerability in VKing, please report it privately via GitHub Security Advisories:

- https://github.com/zazikii/VKing/security/advisories/new

Please include steps to reproduce, affected commit/version, and impact so we can address it promptly.
