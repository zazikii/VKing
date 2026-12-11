# Security Policy

## Security Model

VKing is designed to manage local KVM/QEMU virtual machines safely as a regular unprivileged user:

- **Never runs as root:** `vking` refuses to start if `geteuid() == 0`. All privileged hypervisor operations go through `libvirtd` (via polkit or the `libvirt` group).
- **Minimal POSIX ACLs for ISOs:** When granting QEMU access to an ISO located inside your home directory, VKing only applies traverse-only (`--x`) ACLs on user-owned parent folders and read-only (`r--`) on the ISO file, never modifying system-owned paths or invoking `sudo`.
- **No webviews or embedded browsers:** Native Rust + GTK 4 only.
- **Destructive actions confirmed:** Force Off, Delete VM, Snapshot Restore, and Snapshot Delete always require explicit confirmation; VM disks are preserved on deletion unless explicitly checked.

## Reporting a Vulnerability

If you discover a security vulnerability in VKing, please report it privately via GitHub Security Advisories:

- https://github.com/zazikii/VKing/security/advisories/new

Please include steps to reproduce, affected commit/version, and impact so we can address it promptly.
