# Security Policy

## Security Model

VKing is designed to manage local KVM/QEMU virtual machines as a regular user with explicit trust boundaries between host and guest:

- **Never runs as root (and `libvirt` group equivalence):** `vking` refuses to start if `geteuid() == 0`. All privileged hypervisor operations go through `libvirtd` via polkit or the `libvirt` group. **Note:** membership in the `libvirt` group is root-equivalent on the host (because `libvirtd` runs as root and can attach host devices or files to guests); keep this in mind when running `setup.sh` or `usermod -aG libvirt`.
- **No automatic ACL grants:** VKing never runs `setfacl` automatically on VM start, never modifies `$HOME` (or any parent of `$HOME`), never falls back to the shared `nobody` account, refuses hidden dot-paths (`.ssh`, `.gnupg`, `.config`, etc.), and never grants read-write ACLs automatically. Only when QEMU reports `Permission denied` for read-only media (`<disk device='cdrom'>` or `<readonly/>`) explicitly declared in the VM's XML — outside a restricted `0700` `$HOME`, with a dedicated QEMU account (`libvirt-qemu` / `qemu`) — does a banner button offer to grant read-only (`r--`) access (naming the exact file and account, passing `--` before paths, persisting grants to `~/.local/state/vking/acl-grants.tsv`, and revoking them when the VM is deleted, including across app restarts). Otherwise VKing instructs you to move the media into `/var/lib/libvirt/images/`.
- **Read-only shared folders by default:** Under `qemu:///system`, libvirt runs `virtiofsd` as host root, giving guest root host-root access inside shared folders. VKing defaults new `virtiofs` shares to `<readonly/>` (requires libvirt 11.0+), warns explicitly on the Shared Folders card (suggesting `nosuid,nodev` on the host), refuses `/`, and requires confirmation before sharing `$HOME` (or its ancestors), sensitive system directories (`/etc`, `/root`, `/var`, `/boot`, `/proc`, `/sys`, `/dev`, `/run`), or hidden dot-paths.
- **Opt-in, focus-gated clipboard sharing (stored outside VM XML):** Clipboard sync is **off by default** per VM and stored locally in `~/.config/vking/clipboard.conf` (`0600`, keyed by VM UUID) so imported VM definitions cannot enable clipboard sharing on their own. Even when enabled via the **Share clipboard** HUD toggle, both host-to-guest and guest-to-host clipboard transfers are gated on VM screen keyboard focus.
- **Local-only libvirt URIs:** VKing v1 only accepts `qemu:///system`, `qemu:///session`, and `test:///default` so local file operations can never act against a remote host's paths.
- **Local-only display transports:** VNC TCP fallback only dials loopback addresses (wildcard `listen` values are mapped to loopback; explicit non-loopback `listen` addresses in domain XML are refused), and a QEMU D-Bus display `address` must be a local `unix:` socket — zbus transports such as `unixexec:` (spawns a process), `tcp:`, `autolaunch:`, and `ibus:` are rejected, so imported VM XML cannot trigger command execution or outbound connections. Clipboard payloads from the guest are capped at 1 MiB on both the VNC and D-Bus paths.
- **Validated display frames (no `mmap` `SIGBUS`):** Frame dimensions, total pixel count (capped at `8192 × 8192` / 256 MiB), strides, and backing buffers from QEMU and VNC are validated before constructing `gdk::MemoryTexture`. D-Bus SHM (`ScanoutMap`) frames are read with `pread(2)` (`FileExt::read_exact_at`) instead of `mmap` so a concurrent memfd truncation returns a clean error instead of raising `SIGBUS`, and oversized VNC `ServerCutText` payloads are drained safely without desynchronizing the stream.
- **No webviews and no shell:** Native Rust + GTK 4 only, with every XML value escaped via `xml_escape` and no `virsh` / `virt-install` calls at runtime. No shell (`sh -c`) is ever spawned; VKing only runs `setfacl` with fixed argument lists (`--`) after you click the explicit read-ACL grant button, and runs `git` / `bash update.sh` / `curl` with fixed arguments when you explicitly use the Settings updater.
- **Narrow host firewall rules:** When UFW is active, `setup.sh` allows only DHCP (`67/udp`), DNS (`53/udp`, `53/tcp`), and NAT route forwarding on `virbr0`, never opening arbitrary host ports to VMs.
- **Destructive actions confirmed:** Force Off, Delete VM, Snapshot Restore, and Snapshot Delete always require explicit confirmation; VM disks are preserved on deletion unless explicitly checked.

## Dependency Audit Note

CI audits `Cargo.lock` against RustSec on every push and pull request. Currently, `zvariant 5.15.1`, `zvariant_derive 5.15.1`, and `zbus_names 4.3.5` (pulled transitively by `zbus 5` / `qemu-display 0.2.1`) carry informational `unmaintained` advisories (`RUSTSEC-2026-0370`, `RUSTSEC-2026-0371`, `RUSTSEC-2026-0372`) because those crates were merged into `zbus 6`. VKing will migrate to `zbus 6` as soon as upstream `qemu-display` supports it; the `ignore:` list in `.github/workflows/ci.yml` is reviewed on every release.

## Reporting a Vulnerability

If you discover a security vulnerability in VKing, please report it privately via GitHub Security Advisories:

- https://github.com/zazikii/VKing/security/advisories/new

Please include steps to reproduce, affected commit/version, and impact so we can address it promptly.
